//! `l8s install`: K3s, AMD's GPU device plugin, and the chart on Linux; Rancher Desktop and the
//! chart on Windows.

use std::fmt::{self, Write as _};
use std::fs;
use std::io::{ErrorKind, IsTerminal};
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use k8s_openapi::api::apps::v1::{DaemonSet, Deployment};
use k8s_openapi::api::core::v1::{Node, Pod, Secret};
use k8s_openapi::api::networking::v1::ServiceCIDR;
use kube::api::ListParams;
use kube::{Api, Client};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::config::{Chart, File, K3sOrigin, OPERATORS, RELEASE_VERSION, Settings};
use crate::fits::{Fits, K3S_STORAGE};
use crate::join::registry_of;
use crate::models;
use crate::plan::{DevicePlugin, Input, Kube, Plan, Run, Step};
use crate::registry::{CA_CERT, Existing, REGISTRY_CA, REGISTRY_PORT, registries_steps};
use crate::status;

pub const K3S_VERSION: &str = "v1.37.2+k3s1";
/// K3s's install script at `K3S_VERSION`'s tag.
pub const K3S_INSTALL_SH_SHA256: &str =
    "ed01f89fd977bf20ac1516bbebf8370bf3ddbaa55dac8aba610956a4c78cc00b";
/// Where `--image-archive` puts the gateway's image, for K3s to import as it starts.
pub const GATEWAY_ARCHIVE: &str = "/var/lib/rancher/k3s/agent/images/l8s-gateway.tar";
pub const K3S_KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";
pub const K3S_DATA: &str = "/var/lib/rancher/k3s";
pub const K3S_BINARY: &str = "/usr/local/bin/k3s";
/// The kubelet's flags on every host, one a line, after K3s's CIS hardening guide: the kernel
/// settings it needs checked rather than set; a PID cap per pod, so a fork bomb in an agent or a
/// sandbox can't take the host's PIDs; the container runtime's seccomp profile for every pod; and
/// only TLS ciphers with forward secrecy and authenticated encryption.
const K3S_KUBELET: &str = include_str!("k3s/kubelet.args");
/// The K3s server's own flags, after K3s's CIS hardening guide, one a line, as CI's K3s takes them
/// too.
const K3S_SERVER_ARGS: &str = include_str!("k3s/server.args");
/// The kernel settings the kubelet sets itself unless `--protect-kernel-defaults` has it only
/// check them, all six, though K3s's hardening guide lists four.
const KUBELET_SYSCTLS: &str = include_str!("k3s/90-kubelet.conf");
pub const KUBELET_SYSCTLS_FILE: &str = "/etc/sysctl.d/90-kubelet.conf";
/// The kernel's settings that file sets, as they were before l8s first changed them, for l8s
/// uninstall to restore; not a .conf, so no boot applies it. It's there only where l8s found no
/// such file, so it shows that file is l8s's.
pub const KERNEL_BEFORE: &str = "/etc/sysctl.d/90-kubelet.conf.before";
/// The kernel's own defaults for those settings, which `KERNEL_BEFORE` holds where a kubelet ran
/// before l8s, so the settings l8s found were the kubelet's.
pub const KERNEL_DEFAULTS: &str = "vm.panic_on_oom=0\nvm.overcommit_memory=0\nkernel.panic=0\nkernel.panic_on_oops=0\nkernel.keys.root_maxkeys=1000000\nkernel.keys.root_maxbytes=25000000\n";
pub const NO_PANIC_REBOOT: &str = "l8s-no-panic-reboot.service";
pub const NO_PANIC_REBOOT_UNIT: &str = "/etc/systemd/system/l8s-no-panic-reboot.service";
/// The K3s server's own directory, which K3s keeps for root alone and `k3s-uninstall.sh` removes with the
/// cluster, and the files the API server
/// reads there, at the paths K3s's hardening guide gives them.
pub const K3S_SERVER: &str = "/var/lib/rancher/k3s/server";
pub const K3S_AUDIT_POLICY: &str = "/var/lib/rancher/k3s/server/audit.yaml";
pub const K3S_ADMISSION: &str = "/var/lib/rancher/k3s/server/psa.yaml";
/// Each request's metadata, its user, verb, object, and answer's code, never a body, so a Secret's
/// value never reaches the log; Leases, which every host and controller renews every few seconds,
/// would crowd out the rest.
const AUDIT_POLICY: &str = include_str!("k3s/audit.yaml");
/// The days the audit log keeps by default.
pub const AUDIT_DAYS: u32 = 14;
/// The audit log an idle install writes a day, measured on K3s, and the size its files rotate at.
const AUDIT_MB_A_DAY: u32 = 76;
const AUDIT_FILE_MB: u32 = 100;
const AUDIT_GATEWAY: &str = "system:serviceaccount:lemonade:lemonade-gateway";
const AUDIT_NAMESPACES: &str = r#"namespaces: ["lemonade", ""]"#;
/// Restricted Pod Security in every namespace that doesn't set its own, but kube-system, where
/// K3s's and the device plugin's pods run; and a cap on the events the API server takes.
const ADMISSION: &str = include_str!("k3s/psa.yaml");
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
/// The oldest Helm that pulls a chart by digest, as the playbooks pin Open WebUI's and the
/// blueprints' charts, and has every flag l8s passes. CI's Helm 3 job runs this one.
pub const HELM_MINIMUM: (u64, u64, u64) = (3, 17, 0);
/// Each engine's slots on the CPU, where every slot holds its full `ctxSize` of KV cache: 2 serve a
/// chat beside the title and tags requests a chat app sends with it, in 1,154 MiB less than the
/// chart's 4 for the default model.
pub(crate) const CPU_ENGINE_PARALLEL: u32 = 2;
/// The oldest Kubernetes the chart's `kubeVersion` takes.
pub const KUBERNETES_MINIMUM: (u64, u64) = (1, 36);
const DEVICE_PLUGIN_VERSION: &str = "0.22.0";
/// The device plugin's Helm release in kube-system, which l8s labels `INSTALLED_BY`, so a later
/// install upgrades it and leaves a release of the same name it didn't make alone.
pub const DEVICE_PLUGIN_RELEASE: &str = "amd-gpu";
pub const INSTALLED_BY: &str = "l8s.lemonade-server.ai/installed-by";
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

/// What a kernel panic or oops does to a host running K3s, whose kubelet sets `kernel.panic=10` and
/// `kernel.panic_on_oops=1` as it starts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Panic {
    /// Reboots it, with those settings kept from boot and the kubelet refusing to start without
    /// them, as K3s's CIS hardening guide has it.
    #[default]
    Reboot,
    /// Hangs it, with a unit that sets them back to 0 after each start of K3s, as on a shared
    /// machine.
    Hang,
}

impl Panic {
    /// The kubelet's flags, `K3S_KUBELET`'s, without `--protect-kernel-defaults` to hang.
    pub fn kubelet_flags(self) -> String {
        K3S_KUBELET
            .lines()
            .filter(|flag| self == Panic::Reboot || *flag != "--protect-kernel-defaults")
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The steps before K3s starts as `service`, such as `k3s-agent`: to reboot, the kernel
    /// settings the kubelet checks, kept for every boot, then set, after removing the unit, if
    /// `unit_here`, from an earlier hang; to hang, that unit, in place of those settings.
    pub fn steps(self, service: &str, unit_here: bool) -> Vec<Step> {
        match self {
            Panic::Reboot => [
                Step::Run(Run::root([
                    "systemctl",
                    "disable",
                    "--now",
                    NO_PANIC_REBOOT,
                ])),
                Step::Run(Run::root(["rm", "-f", NO_PANIC_REBOOT_UNIT])),
            ]
            .into_iter()
            .filter(|_| unit_here)
            .chain([
                root_file(
                    KUBELET_SYSCTLS_FILE,
                    "0644",
                    KUBELET_SYSCTLS,
                    format!(
                        "the kernel settings the kubelet checks: {}",
                        KUBELET_SYSCTLS.trim_end().replace('\n', ", ")
                    ),
                ),
                Step::Run(Run::root(["sysctl", "-p", KUBELET_SYSCTLS_FILE])),
            ])
            .collect(),
            Panic::Hang => vec![
                root_file(
                    NO_PANIC_REBOOT_UNIT,
                    "0644",
                    no_panic_reboot_unit(service),
                    format!(
                        "a unit that, at each start of {service}, sets kernel.panic and kernel.panic_on_oops to 0 once its kubelet has set them"
                    ),
                ),
                Step::Run(Run::root(["rm", "-f", KUBELET_SYSCTLS_FILE])),
                Step::Run(Run::root(["systemctl", "enable", NO_PANIC_REBOOT])),
            ],
        }
    }
}

/// The unit that keeps a kernel panic from rebooting a host running K3s as `service`. The kubelet
/// sets `kernel.panic` and `kernel.panic_on_oops` once per start, so at each start of `service`,
/// the unit sets them to 0, and once they change, 2 s on, sets them to 0 again and exits; one that
/// changed before it started stays 0. It gives up after 10 minutes.
pub fn no_panic_reboot_unit(service: &str) -> String {
    format!(
        "[Unit]\nDescription=Hang rather than reboot on a kernel panic, after {service}'s kubelet sets it to reboot\nAfter={service}.service\nPartOf={service}.service\n\n[Service]\nType=oneshot\nTimeoutStartSec=11min\nSuccessExitStatus=SIGTERM\nExecStart=/bin/sh -c 'z() {{ sysctl -qw kernel.panic=0 kernel.panic_on_oops=0; }}; z; for i in $$(seq 600); do if [ \"$$(cat /proc/sys/kernel/panic)$$(cat /proc/sys/kernel/panic_on_oops)\" != 00 ]; then sleep 2; z; exit; fi; sleep 1; done'\n\n[Install]\nWantedBy={service}.service\n"
    )
}

/// The udev rule that keeps amdgpu's `enforce_isolation` at 1 on each GPU, from the moment it binds.
pub const GPU_ISOLATION_RULE: &str = "/etc/udev/rules.d/90-l8s-gpu-isolation.rules";
/// Why `--no-gpu-isolation` is refused where l8s installs no K3s on this host.
const NOT_HERE: &str = "--no-gpu-isolation sets up amdgpu on the Linux host l8s installs K3s on, and this install runs none";
/// The rule's file, which l8s install and join write there, and which l8s removes only as it wrote it:
/// amdgpu takes one value per partition of a GPU, so the rule writes back what the GPU reports with
/// each value 1.
pub const GPU_ISOLATION_UDEV: &str = "# l8s install or l8s join wrote this file, and l8s uninstall removes it.\nACTION==\"add|bind\", SUBSYSTEM==\"pci\", DRIVER==\"amdgpu\", TEST==\"enforce_isolation\", TEST==\"run_cleaner_shader\", PROGRAM==\"/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation\", ATTR{enforce_isolation}=\"%c\"\n";
/// The rule an earlier l8s wrote there, without the cleaner shader's test, which is l8s's too.
const GPU_ISOLATION_UDEV_EARLIER: &str = "# l8s install or l8s join wrote this file, and l8s uninstall removes it.\nACTION==\"add|bind\", SUBSYSTEM==\"pci\", DRIVER==\"amdgpu\", TEST==\"enforce_isolation\", PROGRAM==\"/usr/bin/sed s/[0-3]/1/g /sys%p/enforce_isolation\", ATTR{enforce_isolation}=\"%c\"\n";

/// Whether amdgpu runs one GPU process at a time on each of this host's GPUs that can, and clears
/// the GPU's local memory between them, which `ROCm` leaves for any process running beside it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuIsolation {
    #[default]
    On,
    Off,
}

impl GpuIsolation {
    /// The steps that turn it on for each of `gpus` that can isolate, writing the udev rule that
    /// sets each to 1 as it binds, unless a file l8s didn't write holds its place (`rule`), and 1
    /// now; or off, where the rule l8s wrote is here, 0 now, then the rule removed, which marks the
    /// reset unfinished until each write succeeds. A GPU whose setting can't be read stops the
    /// reset, keeping the rule for a later run.
    pub fn steps(self, gpus: &[AmdGpu], rule: GpuRule) -> Result<Vec<Step>, String> {
        let write = |value: &'static str, partitions: usize, gpu: &AmdGpu| {
            let text = vec![value; partitions].join(" ");
            let mut run = Run::root(["tee".to_owned(), gpu.isolation().display().to_string()]);
            run.stdin = Some(Input::Bytes {
                bytes: format!("{text}\n").into_bytes(),
                shown: text,
            });
            Step::Run(run)
        };
        match self {
            GpuIsolation::On => {
                let able: Vec<Step> = gpus
                    .iter()
                    .filter_map(|gpu| match gpu.partitions {
                        Some(Ok(partitions)) if gpu.cleaner => Some(write("1", partitions, gpu)),
                        _ => None,
                    })
                    .collect();
                if able.is_empty() && rule != GpuRule::Ours {
                    return Ok(Vec::new());
                }
                Ok((rule != GpuRule::Foreign)
                    .then(|| {
                        root_file(
                            GPU_ISOLATION_RULE,
                            "0644",
                            GPU_ISOLATION_UDEV,
                            "a udev rule that sets amdgpu's enforce_isolation to 1, on each of a GPU's partitions, as it binds",
                        )
                    })
                    .into_iter()
                    .chain(able)
                    .collect())
            }
            GpuIsolation::Off if rule == GpuRule::Ours => {
                let mut steps = Vec::new();
                for gpu in gpus {
                    match &gpu.partitions {
                        Some(Ok(partitions)) => steps.push(write("0", *partitions, gpu)),
                        Some(Err(e)) => {
                            return Err(format!(
                                "{}: {e}, so l8s keeps {GPU_ISOLATION_RULE} until it can set it to 0",
                                gpu.isolation().display()
                            ));
                        }
                        None => {}
                    }
                }
                steps.push(Step::Run(Run::root(["rm", "-f", GPU_ISOLATION_RULE])));
                Ok(steps)
            }
            GpuIsolation::Off => Ok(Vec::new()),
        }
    }
}

/// What holds l8s's udev rule's place under a host's root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GpuRule {
    #[default]
    Absent,
    /// The rule l8s writes, as it wrote it, which l8s may remove.
    Ours,
    /// A file l8s didn't write, or can't read, which l8s leaves as it is.
    Foreign,
}

impl GpuRule {
    pub fn at(root: &Path) -> Self {
        let path = root.join(GPU_ISOLATION_RULE.trim_start_matches('/'));
        // l8s writes no symlink, so one is an admin's, even one to nothing or to l8s's text.
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return GpuRule::Absent,
            Ok(entry) if entry.is_file() => {}
            _ => return GpuRule::Foreign,
        }
        match fs::read_to_string(&path) {
            Ok(text) if text == GPU_ISOLATION_UDEV || text == GPU_ISOLATION_UDEV_EARLIER => {
                GpuRule::Ours
            }
            _ => GpuRule::Foreign,
        }
    }
}

/// What l8s says of `gpus` that can't isolate, if any.
pub fn gpu_isolation_note(gpus: &[AmdGpu]) -> Option<String> {
    let unable: Vec<String> = gpus
        .iter()
        .filter(|gpu| !matches!(gpu.partitions, Some(Ok(_))) || !gpu.cleaner)
        .map(|gpu| gpu.device.display().to_string())
        .collect();
    (!unable.is_empty()).then(|| format!(
        "amdgpu offers no enforce_isolation, or no cleaner shader, on {}, so GPU processes there run at once, and a Lemonade given a GPU won't start engines of more than one label on this host: update the kernel and the GPU's firmware",
        unable.join(", ")
    ))
}

/// An amdgpu GPU under sysfs, by its DRM card's device directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmdGpu {
    pub device: PathBuf,
    /// How many partitions its `enforce_isolation` sets, one value each, if it has one, or why it
    /// can't be read.
    pub partitions: Option<Result<usize, String>>,
    /// amdgpu runs its cleaner shader here, as it lists `run_cleaner_shader`: without it,
    /// `enforce_isolation` limits no GPU to one process and clears nothing.
    pub cleaner: bool,
}

impl AmdGpu {
    pub fn isolation(&self) -> PathBuf {
        self.device.join("enforce_isolation")
    }

    /// Each DRM card under `sysfs` that amdgpu drives, as Lemonade's pod checks them.
    pub fn all(sysfs: &Path) -> Vec<Self> {
        let mut gpus: Vec<Self> = fs::read_dir(sysfs.join("class/drm"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|card| card.path().join("device"))
            .filter(|device| {
                fs::read_link(device.join("driver"))
                    .is_ok_and(|driver| driver.file_name().is_some_and(|name| name == "amdgpu"))
            })
            .map(|device| {
                let isolation = device.join("enforce_isolation");
                Self {
                    partitions: isolation.exists().then(|| {
                        fs::read_to_string(&isolation)
                            .map(|values| values.split_whitespace().count().max(1))
                            .map_err(|e| e.to_string())
                    }),
                    cleaner: device.join("run_cleaner_shader").exists(),
                    device,
                }
            })
            .collect();
        gpus.sort_by(|a, b| a.device.cmp(&b.device));
        gpus
    }
}

/// The Node of this host among `nodes`, by the hostname K3s annotates its Node with, if one alone
/// has it.
pub fn local_node(nodes: &[Node], hostname: &str) -> Option<String> {
    let mut matching = nodes.iter().filter(|node| {
        node.metadata
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.get("k3s.io/hostname"))
            .is_some_and(|name| name == hostname)
    });
    match (matching.next(), matching.next()) {
        (Some(node), None) => node.metadata.name.clone(),
        _ => None,
    }
}

/// The pods among `pods` that still run, by namespace and name.
pub fn running(pods: &[Pod]) -> Vec<String> {
    pods.iter()
        .filter(|pod| {
            !pod.status
                .as_ref()
                .and_then(|status| status.phase.as_deref())
                .is_some_and(|phase| phase == "Succeeded" || phase == "Failed")
        })
        .map(|pod| {
            format!(
                "{}/{}",
                pod.metadata.namespace.as_deref().unwrap_or_default(),
                pod.metadata.name.as_deref().unwrap_or_default()
            )
        })
        .collect()
}

/// What `left_steps` reads of a host: its name, as K3s annotates its Node with it, its sysfs, and
/// what holds the place of the udev rule l8s writes.
#[derive(Debug, Clone)]
pub struct Here {
    pub hostname: String,
    pub sysfs: PathBuf,
    pub rule: GpuRule,
}

impl Here {
    pub fn this() -> Result<Self, String> {
        Ok(Self {
            hostname: fs::read_to_string("/proc/sys/kernel/hostname")
                .map_err(|e| format!("this host's name: {e}"))?
                .trim()
                .to_owned(),
            sysfs: PathBuf::from("/sys"),
            rule: GpuRule::at(Path::new("/")),
        })
    }
}

/// The Lemonade pods, of any release, that run on the Node of host `hostname`, by namespace and
/// name; or, as the error, why l8s can't tell: which Node is this host's, or what runs there.
pub async fn lemonades_here(client: &Client, hostname: &str) -> Result<Vec<String>, String> {
    let cant = |e: String| format!("l8s can't tell whether a Lemonade pod runs here: {e}");
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| cant(format!("listing Nodes: {e}")))?;
    let node = local_node(&nodes.items, hostname)
        .ok_or_else(|| cant("no one Node of the cluster's is this host's".to_owned()))?;
    let pods = Api::<Pod>::all(client.clone())
        .list(
            &ListParams::default()
                .labels("app.kubernetes.io/name=l8s,app.kubernetes.io/component=lemonade")
                .fields(&format!("spec.nodeName={node}")),
        )
        .await
        .map_err(|e| cant(format!("listing the pods on Node {node}: {e}")))?;
    Ok(running(&pods.items))
}

/// `no_lemonade_here` on the K3s here, through `kubeconfig`, a copy of its own, which this deletes.
pub async fn no_lemonade_in_k3s_here(settings: &Settings, kubeconfig: &Path) -> Result<(), String> {
    let client = Settings {
        kubeconfig: Some(kubeconfig.to_owned()),
        context: None,
        ..settings.clone()
    }
    .client(false)
    .await;
    let checked = match client {
        Ok(client) => no_lemonade_here(&client, &Here::this()?.hostname).await,
        Err(e) => Err(format!(
            "--no-gpu-isolation leaves GPU isolation on, since l8s can't reach the K3s here: {e}"
        )),
    };
    let _ = fs::remove_file(kubeconfig);
    checked
}

/// Refuses `--no-gpu-isolation` on a host where K3s runs while a Lemonade pod, of any release, runs
/// on its Node, or l8s can't tell: Lemonade checks isolation only as it starts, so it would serve on
/// without it.
pub async fn no_lemonade_here(client: &Client, hostname: &str) -> Result<(), String> {
    let lemonades = lemonades_here(client, hostname)
        .await
        .map_err(|e| format!("--no-gpu-isolation leaves GPU isolation on, since {e}"))?;
    if !lemonades.is_empty() {
        return Err(format!(
            "--no-gpu-isolation would leave {} serving without GPU isolation until it restarts: remove it first, as l8s uninstall --keep-k3s does, then run l8s install --no-gpu-isolation",
            lemonades.join(", ")
        ));
    }
    Ok(())
}

/// After an uninstall that keeps K3s, the steps that turn `here`'s GPU isolation off, if l8s turned
/// it on; or why it stays: a Lemonade pod, of any release, still runs on its Node, or the cluster
/// can't say which Node is this host's, or what runs there.
pub async fn left_steps(client: &Client, here: &Here) -> Result<Vec<Step>, String> {
    if here.rule != GpuRule::Ours {
        return Ok(Vec::new());
    }
    let lemonades = lemonades_here(client, &here.hostname).await?;
    if !lemonades.is_empty() {
        return Err(format!(
            "{} on this host still run with it",
            lemonades.join(", ")
        ));
    }
    GpuIsolation::Off.steps(&AmdGpu::all(&here.sysfs), GpuRule::Ours)
}

/// Runs this host's `left_steps`, or says why it keeps its GPU isolation.
pub async fn isolation_left(client: &Client) -> Result<(), String> {
    match left_steps(client, &Here::this()?).await {
        Ok(steps) => {
            for step in steps {
                if let Step::Run(run) = step {
                    run.run(None)?;
                }
            }
        }
        Err(why) => eprintln!("l8s: kept GPU isolation and {GPU_ISOLATION_RULE}: {why}"),
    }
    Ok(())
}

/// Where K3s's installer reads the proxy from, and so K3s and its containerd, as K3s's docs say.
pub const K3S_PROXY_ENV: &str = "/etc/rancher/k3s/l8s-proxy.env";

/// The `CURL_HOME` of K3s's install script, whose `.curlrc` holds `CURL_RETRIES`: root's own, so no
/// other process of yours can change what root's curl does.
pub const K3S_CURL_HOME: &str = "/etc/rancher/k3s/l8s-curl";

/// curl's retries for a download that GitHub, say, fails or stalls for a while, which K3s's install
/// script doesn't ask for itself: a transfer under 1 KiB/s for 20 s stops, and is tried again.
const CURL_RETRIES: &str =
    "retry = 5\nretry-all-errors\nconnect-timeout = 20\nspeed-limit = 1024\nspeed-time = 20\n";

/// `CURL_RETRIES` as flags, for l8s's own downloads.
const CURL_RETRY_FLAGS: [&str; 9] = [
    "--retry",
    "5",
    "--retry-all-errors",
    "--connect-timeout",
    "20",
    "--speed-limit",
    "1024",
    "--speed-time",
    "20",
];
/// The Secret holding a proxy's URL with its password, which the chart's Jobs read.
const PROXY_SECRET: &str = "l8s-proxy";
/// What a host running K3s always reaches directly: itself; the private ranges, which hold the LAN
/// and other hosts, as K3s's docs advise; l8s's pod and Service networks; and Services by name.
const DIRECT: [&str; 9] = [
    "localhost",
    "127.0.0.0/8",
    "::1",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "198.18.0.0/15",
    ".svc",
    ".cluster.local",
];

/// The proxy a host reaches the internet through, from its shell's `HTTPS_PROXY`, `HTTP_PROXY`, and
/// `NO_PROXY`, or their lowercase names, as curl and Helm read them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub https: String,
    pub http: Option<String>,
    pub no: Vec<String>,
    /// What `https`'s host resolves to, which the chart's Jobs may reach.
    pub addresses: Vec<IpAddr>,
}

impl Proxy {
    /// This shell's proxy, if `HTTPS_PROXY` names one.
    pub fn from_env() -> Option<Self> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// The proxy `env` gives, if its `HTTPS_PROXY` names one, with its host's addresses.
    fn from_vars(env: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let var = |name: &str| {
            [name.to_owned(), name.to_lowercase()]
                .iter()
                .find_map(|name| env(name).filter(|value| !value.is_empty()))
        };
        // curl and Go read a proxy without a scheme as http://, and its user information is found only after one.
        let url = |name: &str| {
            var(name).map(|value| {
                if value.contains("://") {
                    value
                } else {
                    format!("http://{value}")
                }
            })
        };
        let https = url("HTTPS_PROXY")?;
        let authority = https
            .split_once("://")
            .map_or(https.as_str(), |(_, rest)| rest);
        let authority = authority.split('/').next().unwrap_or_default();
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        let addresses = (host, 0)
            .to_socket_addrs()
            .or_else(|_| host.to_socket_addrs())
            .map_or_else(
                |_| Vec::new(),
                |found| found.map(|address| address.ip()).collect(),
            );
        Some(Self {
            addresses,
            https,
            http: url("HTTP_PROXY"),
            no: var("NO_PROXY")
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .collect(),
        })
    }

    /// `NO_PROXY`: `DIRECT`, then `direct`, such as the registry's host, then the shell's own.
    pub fn no_proxy(&self, direct: &[&str]) -> String {
        let mut entries: Vec<&str> = Vec::new();
        for entry in DIRECT
            .iter()
            .chain(direct)
            .copied()
            .chain(self.no.iter().map(String::as_str))
        {
            if !entries.contains(&entry) {
                entries.push(entry);
            }
        }
        entries.join(",")
    }

    /// The chart's `proxy` values, for its download and build Jobs, in `path`, a file only you may
    /// read.
    /// A URL that carries a user, a password, or a token in its place names the Secret
    /// `PROXY_SECRET`, which holds it, and the proxy without them.
    pub fn chart_values(&self, path: PathBuf) -> Step {
        let (https, secret) = match without_credentials(&self.https) {
            Some(bare) => (bare, PROXY_SECRET),
            None => (self.https.clone(), ""),
        };
        let text = json!({"proxy": {
            "https": https,
            "existingSecret": secret,
            "noProxy": self.no,
            "cidrs": self.addresses.iter().map(|address| match address {
                IpAddr::V4(_) => format!("{address}/32"),
                IpAddr::V6(_) => format!("{address}/128"),
            }).collect::<Vec<_>>(),
        }})
        .to_string();
        Step::Private {
            path,
            shown: text.clone(),
            text,
        }
    }

    /// The Secret `PROXY_SECRET` in `namespace`, holding the URL, if it carries a password.
    pub fn secret(&self, namespace: &str) -> Option<Step> {
        without_credentials(&self.https)?;
        Some(Step::Kube(Kube::ProxySecret {
            namespace: namespace.to_owned(),
            name: PROXY_SECRET.to_owned(),
            url: Input::Bytes {
                bytes: self.https.clone().into_bytes(),
                shown: "the proxy's URL".to_owned(),
            },
        }))
    }

    /// Root writes the proxy for K3s's installer to pass to K3s, with `direct` reached directly too.
    pub fn k3s_env(&self, direct: &[&str]) -> Step {
        let quoted = |value: &str| format!("'{}'", value.replace('\'', r"'\''"));
        let mut lines = vec![("HTTPS_PROXY", self.https.as_str())];
        if let Some(http) = &self.http {
            lines.push(("HTTP_PROXY", http));
        }
        let no = self.no_proxy(direct);
        lines.push(("NO_PROXY", &no));
        let text = lines
            .iter()
            .map(|(name, value)| format!("{name}={}\n", quoted(value)))
            .collect::<Vec<_>>()
            .concat();
        let shown = lines
            .iter()
            .map(|(name, value)| match *name {
                "NO_PROXY" => format!("{name}={value}"),
                _ => format!("{name}={}", redacted(value)),
            })
            .collect::<Vec<_>>()
            .join(", ");
        root_file(
            K3S_PROXY_ENV,
            "0600",
            text,
            format!("the proxy for K3s: {shown}"),
        )
    }
}

/// `url` without its user information, a user and password or a token, if it carries any.
pub fn without_credentials(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    let (_, host) = authority.rsplit_once('@')?;
    Some(format!("{scheme}://{host}{path}"))
}

/// `url` with any user information in it replaced, for a plan to print.
pub fn redacted(url: &str) -> String {
    without_credentials(url)
        .map_or_else(|| url.to_owned(), |bare| bare.replacen("://", "://***@", 1))
}

/// What the plan depends on about this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    pub os: Os,
    /// The CPU's architecture, as Rust names it, such as `x86_64`.
    pub arch: &'static str,
    /// Who keys are issued as, in `l8s:operators`.
    pub login: String,
    /// The group that may open the GPU's device files.
    pub render_gid: Option<u32>,
    /// The unit from an earlier `--no-panic-reboot` is here.
    pub panic_unit: bool,
    /// This host's amdgpu GPUs.
    pub gpus: Vec<AmdGpu>,
    /// What holds the place of the udev rule l8s writes for GPU isolation.
    pub gpu_isolation_rule: GpuRule,
    /// The kernel's settings the kubelet changes, before any l8s install or join here changed them.
    pub kernel_before: Option<String>,
    /// The GPU memory engines may take, in MiB, for the chart's `gpuMemoryMiB`.
    pub gpu_memory_mib: Option<u64>,
    /// The address other hosts reach this one at, where l8s installs K3s: its route's source.
    pub address: Option<String>,
    /// K3s's registries.yaml here, where l8s installs K3s, which l8s adds its entries to.
    pub registries: Existing,
    /// The proxy this host reaches the internet through, if any.
    pub proxy: Option<Proxy>,
    /// The K3s already here.
    pub k3s: K3sHere,
}

/// The K3s a host already has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum K3sHere {
    #[default]
    None,
    /// A K3s server, whose kubeconfig root may read.
    Server,
    /// K3s's binary or data, with no server's kubeconfig: an agent, or what's left of one.
    NoServer,
}

impl K3sHere {
    /// How the K3s server l8s install sets up from this came to be, by config.json's `recorded`
    /// origin: created where there was none, else as recorded, or adopted with no record.
    fn origin(self, recorded: Option<K3sOrigin>) -> K3sOrigin {
        match self {
            Self::None => K3sOrigin::Created,
            Self::Server | Self::NoServer => recorded.unwrap_or(K3sOrigin::Adopted),
        }
    }

    pub fn this() -> Self {
        if Path::new(K3S_KUBECONFIG).exists() {
            Self::Server
        } else if Path::new(K3S_DATA).exists() || Path::new(K3S_BINARY).exists() {
            Self::NoServer
        } else {
            Self::None
        }
    }
}

/// The K3s server on this host, as `l8s install` finds it before it changes anything.
pub struct K3sServer {
    pub nodes: Vec<Node>,
    pub services: ServiceCIDR,
    /// Its version, such as v1.37.2+k3s1.
    pub version: String,
    pub traefik: bool,
    /// Its service's arguments after `server`.
    pub args: Vec<String>,
}

impl K3sServer {
    /// Reads the cluster at `kubeconfig`, K3s's own, and its service's command line.
    pub async fn read(settings: &Settings, kubeconfig: &Path) -> Result<Self, String> {
        let unreachable = |e: kube::Error| {
            format!(
                "K3s is on this host, but its API server didn't answer ({e}), so l8s can't tell whether it may set K3s up again: start it with sudo systemctl start k3s and run l8s install again, or install on a cluster of your own with l8s install --no-k3s"
            )
        };
        let client = Settings {
            kubeconfig: Some(kubeconfig.to_owned()),
            context: None,
            ..settings.clone()
        }
        .client(false)
        .await?;
        let version = client
            .apiserver_version()
            .await
            .map_err(unreachable)?
            .git_version;
        let nodes = Api::<Node>::all(client.clone())
            .list(&ListParams::default())
            .await
            .map_err(unreachable)?
            .items;
        let services = Api::<ServiceCIDR>::all(client.clone())
            .get("kubernetes")
            .await
            .map_err(|e| format!("reading ServiceCIDR kubernetes: {e}"))?;
        let traefik = Api::<Deployment>::namespaced(client, "kube-system")
            .get_opt("traefik")
            .await
            .map_err(|e| format!("reading Deployment kube-system/traefik: {e}"))?
            .is_some();
        let shown = Command::new("systemctl")
            .args(["show", "k3s", "--property=ExecStart", "--value"])
            .output()
            .map_err(|e| format!("systemctl show k3s: {e}"))?;
        Ok(Self {
            nodes,
            services,
            version,
            traefik,
            args: service_args(&String::from_utf8_lossy(&shown.stdout)),
        })
    }

    /// Refuses a K3s that `flags`, K3s's installer's for this install, would change past what it
    /// can take: its networks, which a running cluster can't move, a version back or more than
    /// one minor on, Traefik, or flags of its own.
    pub fn check(&self, flags: &[String]) -> Result<(), String> {
        let ours = on_k3s_networks(&self.nodes, &self.services);
        let mut changes = Vec::new();
        if !ours {
            let pods: Vec<&str> = self
                .nodes
                .iter()
                .flat_map(|node| {
                    node.spec
                        .iter()
                        .flat_map(|spec| spec.pod_cidrs.iter().flatten())
                })
                .map(String::as_str)
                .collect();
            let services: Vec<&str> = self
                .services
                .spec
                .iter()
                .flat_map(|spec| spec.cidrs.iter().flatten())
                .map(String::as_str)
                .collect();
            // A Node has no pod network for a moment after it's Ready.
            let moved: Vec<String> = [("pods", pods), ("Services", services)]
                .into_iter()
                .map(|(what, ranges)| {
                    if ranges.is_empty() {
                        format!("its {what}, which have no network yet,")
                    } else {
                        format!("its {what} from {}", ranges.join(", "))
                    }
                })
                .collect();
            changes.push(format!(
                "move {} to {} and {}, which K3s can't do to a running cluster",
                moved.join(" and "),
                k3s_network("--cluster-cidr"),
                k3s_network("--service-cidr")
            ));
        }
        let (here, pinned) = (k3s_release(&self.version), k3s_release(K3S_VERSION));
        if here > pinned {
            changes.push(format!(
                "take it back from {} to {K3S_VERSION}, which Kubernetes doesn't support",
                self.version
            ));
        } else if here.0 + 1 < pinned.0 {
            changes.push(format!(
                "take it from {} to {K3S_VERSION}, more than one minor version at once, which Kubernetes doesn't support; upgrade it one minor version at a time first",
                self.version
            ));
        } else if !ours && here != pinned {
            changes.push(format!("take it from {} to {K3S_VERSION}", self.version));
        }
        if !ours {
            if self.traefik {
                changes.push("remove Traefik".to_owned());
            }
            let dropped: Vec<&str> = self
                .args
                .iter()
                .filter(|arg| !flags.contains(arg))
                .map(String::as_str)
                .collect();
            if !dropped.is_empty() {
                changes.push(format!("drop its flags {}", dropped.join(" ")));
            }
        }
        if changes.is_empty() {
            return Ok(());
        }
        Err(format!(
            "K3s {} already runs here, and l8s install would {}. To install Lemonnetes on it as it is, run l8s install --no-k3s; to let l8s install set K3s up, remove it and all it runs with sudo k3s-uninstall.sh, and run l8s install again",
            self.version,
            changes.join("; ")
        ))
    }
}

/// A K3s version's minor, patch, and K3s build, such as (37, 2, 1) for v1.37.2+k3s1.
fn k3s_release(version: &str) -> (u32, u32, u32) {
    let (kubernetes, build) = version
        .trim_start_matches('v')
        .split_once("+k3s")
        .unwrap_or((version, "0"));
    let mut numbers = kubernetes
        .split('.')
        .skip(1)
        .map(|number| number.parse().unwrap_or(0));
    (
        numbers.next().unwrap_or(0),
        numbers.next().unwrap_or(0),
        build.parse().unwrap_or(0),
    )
}

/// The arguments after `server` in `systemctl show k3s --property=ExecStart --value`'s output.
fn service_args(shown: &str) -> Vec<String> {
    shown
        .split(" ; ")
        .find_map(|field| field.trim().strip_prefix("argv[]="))
        .map_or_default(|argv| {
            argv.split_whitespace()
                .skip_while(|arg| *arg != "server")
                .skip(1)
                .map(str::to_owned)
                .collect()
        })
}

/// Reads the K3s server here, at `kubeconfig`, a copy of its own that only this check reads, then
/// refuses what [`K3sServer::check`] refuses.
pub async fn check_k3s_here(
    settings: &Settings,
    kubeconfig: &Path,
    flags: &[String],
) -> Result<(), String> {
    let read = K3sServer::read(settings, kubeconfig).await;
    let _ = fs::remove_file(kubeconfig);
    read?.check(flags)
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub models: Vec<String>,
    pub cpu: bool,
    pub no_k3s: bool,
    pub gateway_image: Option<String>,
    pub lemonade_image: Option<String>,
    pub image_archive: Option<PathBuf>,
    /// The groups that may open the GPU's device files on the cluster's node.
    pub device_groups: Vec<u32>,
    /// Values files for the chart, in Helm's order.
    pub values: Vec<PathBuf>,
    pub panic: Panic,
    pub gpu_isolation: GpuIsolation,
    /// Lets an upgrade with `values` remove models and engines the release has.
    pub allow_removal: bool,
    /// The registry's host, as other hosts reach the K3s server, in place of its address.
    pub registry_host: Option<String>,
    /// The host kind the K3s server takes when values first give a one-host install `hostKinds`.
    pub server_kind: Option<String>,
    /// Run as several hosts, this one the first, from a fresh install, or from now on.
    pub several_hosts: SeveralHosts,
    /// The days the K3s server keeps its API server's audit log; none keeps the last install's.
    pub audit_days: Option<u32>,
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

impl SeveralHosts {
    /// From `--several-hosts`, and `--yes`, which switches without asking.
    pub fn of(several_hosts: bool, yes: bool) -> Self {
        match (several_hosts, yes) {
            (false, _) => Self::No,
            (true, false) => Self::Ask,
            (true, true) => Self::Yes,
        }
    }
}

impl Options {
    /// Whether this `l8s install` asks for nothing but what hosts need: no models, devices, CPU,
    /// images, or audit log days, which only a full install sets.
    fn serves_hosts_alone(&self) -> bool {
        self.models.is_empty()
            && !self.cpu
            && self.gateway_image.is_none()
            && self.lemonade_image.is_none()
            && self.image_archive.is_none()
            && self.device_groups.is_empty()
            && self.audit_days.is_none()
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
            if self.run_plan(&plan, settings, dry_run).await? {
                eprintln!(
                    "l8s: upgraded {} for its hosts as they are.",
                    settings.release
                );
            }
            return Ok(());
        }
        if hosts && let Some(grow) = crate::grow::grow(self, settings).await? {
            // Hosts that joined, labeled and served on, with nothing else to install.
            let plan = grow.removals.clone().allowed(
                crate::grow::plan(&grow, self, settings, RELEASE_VERSION)?,
                self.allow_removal,
            )?;
            announce(&grow);
            if grow.switch && self.several_hosts != SeveralHosts::No && !dry_run {
                confirm(self.several_hosts == SeveralHosts::Yes)?;
            }
            if self.run_plan(&plan, settings, dry_run).await? {
                eprintln!("l8s: serving on {}.", hosts_of(&grow));
            }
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
            // Removals::of's dry run meets Helm's own refusal of a pending release first.
            check_release(settings, None)?;
            let plan = Removals::of(&plan, settings)?.allowed(plan, self.allow_removal)?;
            if self.run_plan(&plan, settings, dry_run).await? {
                eprintln!("l8s: upgraded {} with the values given.", settings.release);
            }
            return Ok(());
        }
        let (plan, installed) = plan(
            &Host::this(self, Path::new("/sys"))?,
            self,
            &if self.no_k3s {
                settings.pinned(
                    std::env::var_os("KUBECONFIG").as_deref(),
                    std::env::home_dir().as_deref(),
                )?
            } else {
                settings.clone()
            },
            RELEASE_VERSION,
        )?;
        if self.no_k3s && !dry_run && installed.context.is_none() {
            return Err("the kubeconfig names no current context, so l8s can't tell which cluster to install on: name it with --context".to_owned());
        }
        let cluster = self.cluster(&installed);
        if dry_run {
            println!("{cluster}");
            print!("{plan}");
            if self.several_hosts != SeveralHosts::No {
                println!(
                    "\nThen, once it serves, l8s switches it to several hosts, this host the first, as l8s install --several-hosts does on an install that runs on one host."
                );
            }
            return Ok(());
        }
        eprintln!("l8s: {cluster}");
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
        eprint!("{}", self.next_steps(&installed).await);
        Ok(())
    }

    /// What `next_steps` says once this install of `installed` succeeds, as it serves the gateway
    /// or not.
    async fn next_steps(&self, installed: &Settings) -> String {
        let model = self.models.first().map(String::as_str);
        next_steps(Os::this(), model, has_gateway(installed).await)
    }

    /// The K3s server's flags, with its audit log kept `--audit-days`, else the last install's in
    /// `settings`, else 14 days, which `file` records.
    fn k3s_server_flags(&self, settings: &Settings, file: &mut File) -> Vec<String> {
        let days = self
            .audit_days
            .or(settings.file.audit_days)
            .unwrap_or(AUDIT_DAYS);
        file.audit_days = Some(days);
        k3s_server_flags(self.panic, days)
    }

    /// The cluster `installed` reaches, as the plan names it first.
    fn cluster(&self, installed: &Settings) -> String {
        let context = installed
            .context
            .clone()
            .or_else(|| installed.context_name())
            .unwrap_or_else(|| {
                if self.no_k3s {
                    "none, since the kubeconfig names no current context".to_owned()
                } else {
                    "this host's K3s, once the plan installs it".to_owned()
                }
            });
        match &installed.kubeconfig {
            Some(path) => format!("cluster: {context}, in {}", path.display()),
            None => format!("cluster: {context}"),
        }
    }

    /// Prints `plan`, an upgrade that leaves this host as it is, after its cluster, with `dry_run`, or
    /// else names its cluster and runs it, and says whether it ran.
    async fn run_plan(
        &self,
        plan: &Plan,
        installed: &Settings,
        dry_run: bool,
    ) -> Result<bool, String> {
        if self.gpu_isolation == GpuIsolation::Off {
            return Err(format!(
                "release {} exists, so this l8s install only upgrades it and leaves the host as it is: run l8s install --no-gpu-isolation on a release that serves one host without --values, or remove {GPU_ISOLATION_RULE} and write 0 to each GPU's enforce_isolation yourself",
                installed.release
            ));
        }
        let cluster = self.cluster(installed);
        if dry_run {
            println!("{cluster}");
            print!("{plan}");
            return Ok(false);
        }
        eprintln!("l8s: {cluster}");
        plan.run(installed).await?;
        Ok(true)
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
            check_panic(options.panic, systemd())?;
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
        let gpus = if os == Os::Linux && !options.no_k3s {
            AmdGpu::all(sysfs)
        } else {
            Vec::new()
        };
        if options.gpu_isolation == GpuIsolation::On
            && let Some(note) = gpu_isolation_note(&gpus)
        {
            eprintln!("l8s: {note}");
        }
        Ok(Self {
            os,
            arch: std::env::consts::ARCH,
            login,
            render_gid,
            panic_unit: os == Os::Linux && panic_unit_here(),
            gpus,
            gpu_isolation_rule: if os == Os::Linux {
                GpuRule::at(Path::new("/"))
            } else {
                GpuRule::Absent
            },
            kernel_before: (os == Os::Linux)
                .then(|| kernel_before(Path::new("/")))
                .flatten(),
            gpu_memory_mib: local_gpu
                .then(|| crate::live::gpu_memory_mib(sysfs))
                .flatten(),
            address,
            registries,
            proxy: Proxy::from_env(),
            k3s: if os == Os::Linux {
                K3sHere::this()
            } else {
                K3sHere::None
            },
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

/// Refuses a plan whose Helm doesn't run, or is older than [`HELM_MINIMUM`], before any step
/// changes the host: K3s and Rancher Desktop bring none of their own.
pub fn check_helm(helm: &Path) -> Result<(), String> {
    match Command::new(helm).args(["version", "--short"]).output() {
        Ok(output) if output.status.success() => {
            check_helm_version(String::from_utf8_lossy(&output.stdout).trim())
        }
        Ok(output) => Err(format!(
            "{} version --short failed: {}",
            helm.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )),
        Err(e) => Err(format!(
            "l8s runs Helm, and {} doesn't start ({e}): install Helm, as https://helm.sh/docs/intro/install/ says, or name it with --helm or L8S_HELM",
            helm.display()
        )),
    }
}

/// Refuses `short`, what `helm version --short` printed, below [`HELM_MINIMUM`] or not a version,
/// as Helm 2's `Client: v2.17.0+ga690bad` isn't.
pub fn check_helm_version(short: &str) -> Result<(), String> {
    match helm_version(short) {
        Some(version) if version >= HELM_MINIMUM => Ok(()),
        _ => {
            let (major, minor, patch) = HELM_MINIMUM;
            Err(format!(
                "l8s needs Helm {major}.{minor}.{patch} or later; you have {short}: install a newer one, as https://helm.sh/docs/intro/install/ says, or name it with --helm or L8S_HELM"
            ))
        }
    }
}

/// Refuses a cluster below [`KUBERNETES_MINIMUM`], from the API server's `major` and `minor`, such
/// as `1` and `35`, or `35+` as some providers give it, or where a build leaves them empty, from
/// its `git_version`, such as `v1.35.2+k3s1`.
pub fn check_kubernetes_version(major: &str, minor: &str, git_version: &str) -> Result<(), String> {
    let mut parts = git_version.trim_start_matches('v').split('.');
    let (major, minor) = if major.is_empty() || minor.is_empty() {
        (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        )
    } else {
        (major, minor)
    };
    let number = |text: &str| {
        text.trim_end_matches('+').parse::<u64>().map_err(|_| {
            format!("the cluster's Kubernetes version, {major}.{minor} ({git_version}), isn't one")
        })
    };
    let (want_major, want_minor) = KUBERNETES_MINIMUM;
    if (number(major)?, number(minor)?) < KUBERNETES_MINIMUM {
        return Err(format!(
            "the cluster runs Kubernetes {major}.{minor}, and Lemonnetes needs {want_major}.{want_minor} or later, so l8s changed nothing there: upgrade the cluster one minor version at a time, as troubleshooting.md says, or install on another"
        ));
    }
    Ok(())
}

/// The major, minor, and patch of a Helm version, such as `v3.22.1+g1234abc` or `v4.0.0`.
pub fn helm_version(short: &str) -> Option<(u64, u64, u64)> {
    let core = short.strip_prefix('v')?.split(['+', '-']).next()?;
    let mut parts = core.split('.').map(|part| part.parse().ok());
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(major)), Some(Some(minor)), Some(Some(patch)), None) => {
            Some((major, minor, patch))
        }
        _ => None,
    }
}

/// Refuses a hang on a host without `systemd` running, which runs its unit.
pub fn check_panic(panic: Panic, systemd: bool) -> Result<(), String> {
    if panic == Panic::Hang && !systemd {
        return Err(
            "--no-panic-reboot runs a systemd unit, and this host doesn't run systemd".to_owned(),
        );
    }
    Ok(())
}

/// Whether systemd runs this host.
pub fn systemd() -> bool {
    Path::new("/run/systemd/system").exists()
}

/// Whether the unit from an earlier `--no-panic-reboot` is on this host.
pub fn panic_unit_here() -> bool {
    Path::new(NO_PANIC_REBOOT_UNIT).exists()
}

/// The settings `KUBELET_SYSCTLS` names, one `name=value` a line, as the kernel of the host whose
/// root directory is `root` has them now; or, if K3s or a kubelet was here before l8s, or its
/// settings still are, the kernel's defaults; or none, where `KERNEL_BEFORE` holds them already, from an earlier install
/// or join, or `KUBELET_SYSCTLS_FILE` is someone else's.
pub fn kernel_before(root: &Path) -> Option<String> {
    let [record, sysctls, k3s] = [KERNEL_BEFORE, KUBELET_SYSCTLS_FILE, K3S_BINARY]
        .map(|path| root.join(path.trim_start_matches('/')));
    if record.exists() || sysctls.exists() {
        return None;
    }
    let proc_sys = root.join("proc/sys");
    let [panic, oops] = ["kernel/panic", "kernel/panic_on_oops"]
        .map(|path| fs::read_to_string(proc_sys.join(path)).map(|value| value.trim().to_owned()));
    // The kubelet's pair, which no distribution sets, stays until a reboot, as after
    // k3s-uninstall.sh.
    if k3s.exists()
        || kubelet_runs(&root.join("proc")).is_some()
        || (panic.is_ok_and(|panic| panic == "10") && oops.is_ok_and(|oops| oops == "1"))
    {
        return Some(KERNEL_DEFAULTS.to_owned());
    }
    Some(
        KUBELET_SYSCTLS
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter_map(|(name, _)| {
                let value = fs::read_to_string(proc_sys.join(name.replace('.', "/"))).ok()?;
                Some(format!("{name}={}\n", value.trim()))
            })
            .collect(),
    )
}

/// A process under `proc` that is a kubelet, or K3s or RKE2, which run their own: its command and
/// process ID.
pub fn kubelet_runs(proc: &Path) -> Option<String> {
    fs::read_dir(proc).ok()?.flatten().find_map(|entry| {
        let pid = entry.file_name().to_string_lossy().parse::<u32>().ok()?;
        let line = fs::read(entry.path().join("cmdline")).ok()?;
        let command = String::from_utf8_lossy(line.split(|byte| *byte == 0).next()?).into_owned();
        // K3s retitles itself, as "k3s server", in one argument.
        let program = command.split_whitespace().next()?.rsplit('/').next()?;
        ["kubelet", "k3s", "rke2"]
            .contains(&program)
            .then(|| format!("{command} (process {pid})"))
    })
}

/// Root keeps `before`, the kernel's settings before the kubelet's, for l8s uninstall.
pub fn kernel_record(before: Option<&str>) -> Option<Step> {
    let before = before?;
    Some(root_file(
        KERNEL_BEFORE,
        "0644",
        before,
        format!(
            "the kernel's settings before K3s, which l8s uninstall restores: {}",
            before.trim_end().replace('\n', ", ")
        ),
    ))
}

/// Refuses a host where `kernel.yama.ptrace_scope` is 0, where Lemonade's pod won't start.
pub fn check_ptrace_scope() -> Result<(), String> {
    let scope = fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope").unwrap_or_default();
    if scope.trim() == "0" {
        return Err("kernel.yama.ptrace_scope is 0, so an engine could read another engine's memory, and Lemonade's pod won't start: set it to 1 with sudo sysctl kernel.yama.ptrace_scope=1, and in /etc/sysctl.d to keep it".to_owned());
    }
    Ok(())
}

/// What runs AMD's GPU device plugin, by `amd_device_plugin`, where l8s leaves it as it is, or none,
/// where l8s installs its own; `revisions`, those of Helm's release `amd-gpu` in kube-system, or why
/// l8s couldn't list them. Refuses that release when l8s didn't install it, or when l8s can't read
/// it and finds no plugin otherwise.
pub fn device_plugin_runs(
    nodes: &[Node],
    daemon_sets: &[DaemonSet],
    revisions: Result<&[Secret], &String>,
) -> Result<Option<String>, String> {
    let revisions = match revisions {
        Ok(revisions) => revisions,
        // Without its release, a plugin found is someone's, and none found could be l8s's own.
        Err(e) => {
            return amd_device_plugin(nodes, daemon_sets, false)
                .map(Some)
                .ok_or(e.clone());
        }
    };
    // Helm keeps an uninstalled release's history for helm install --replace, so only the newest
    // revision says whose the release is now.
    let own = revisions
        .iter()
        .filter_map(|secret| secret.metadata.labels.as_ref())
        .max_by_key(|labels| labels.get("version").and_then(|v| v.parse::<u64>().ok()))
        .and_then(|labels| labels.get(INSTALLED_BY))
        .is_some_and(|by| by == "l8s");
    if let Some(found) = amd_device_plugin(nodes, daemon_sets, own) {
        return Ok(Some(found));
    }
    if !own && !revisions.is_empty() {
        return Err(format!(
            "kube-system already has a Helm release named {DEVICE_PLUGIN_RELEASE}, which l8s didn't install, and l8s's device plugin would upgrade it: if it's AMD's device plugin, wait until a Node offers amd.com/gpu, else rename or remove that release, and run l8s install again"
        ));
    }
    Ok(None)
}

/// What already runs AMD's GPU device plugin on a cluster, other than the release l8s installs,
/// `amd-gpu` in kube-system, when `own` says that release is l8s's: as `DaemonSet namespace/name`,
/// one running its image, as its own manifest, a Helm release of its chart, and the AMD GPU
/// Operator make; else, with no release of l8s's, as `Node name`, a `Node` with an allocatable
/// `amd.com/gpu` resource; its capacity keeps one after its plugin is gone.
pub fn amd_device_plugin(nodes: &[Node], daemon_sets: &[DaemonSet], own: bool) -> Option<String> {
    let annotation = |daemon_set: &DaemonSet, key: &str| {
        daemon_set
            .metadata
            .annotations
            .as_ref()
            .and_then(|annotations| annotations.get(key).cloned())
    };
    daemon_sets
        .iter()
        .filter(|daemon_set| {
            !(own
                && annotation(daemon_set, "meta.helm.sh/release-name").as_deref()
                    == Some(DEVICE_PLUGIN_RELEASE)
                && annotation(daemon_set, "meta.helm.sh/release-namespace").as_deref()
                    == Some("kube-system"))
        })
        .find(|daemon_set| {
            daemon_set
                .spec
                .template
                .spec
                .iter()
                .flat_map(|pod| &pod.containers)
                .filter_map(|container| container.image.as_deref())
                .any(|image| image.contains("rocm/k8s-device-plugin"))
        })
        .map(|daemon_set| {
            format!(
                "DaemonSet {}/{}",
                daemon_set.metadata.namespace.as_deref().unwrap_or_default(),
                daemon_set.metadata.name.as_deref().unwrap_or_default()
            )
        })
        .or_else(|| {
            nodes
                .iter()
                .filter(|_| !own)
                .find(|node| {
                    node.status
                        .iter()
                        .flat_map(|status| status.allocatable.iter().flatten())
                        .any(|(resource, quantity)| {
                            resource.starts_with("amd.com/gpu") && quantity.0 != "0"
                        })
                })
                .map(|node| format!("Node {}", node.metadata.name.as_deref().unwrap_or_default()))
        })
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
    refuse_what_doesnt_apply(host, options)?;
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
        k3s: k3s.then(|| host.k3s.origin(settings.file.k3s)),
        namespace: Some(settings.namespace.clone()),
        release: Some(settings.release.clone()),
        chart: named.then(|| chart.clone()),
        chart_version: settings.chart_version.clone(),
        as_user: Some(host.login.clone()),
        as_groups: vec![OPERATORS.to_owned()],
        ..settings.file.clone()
    };
    if k3s {
        let flags = options.k3s_server_flags(settings, &mut file);
        if host.k3s == K3sHere::Server {
            steps.extend(k3s_here_steps(settings, flags.clone()));
        }
        let registry = options
            .registry_host
            .as_deref()
            .or(host.address.as_deref())
            .ok_or("no address for the registry: name it with --registry-host")?;
        steps.extend(k3s_server_steps(
            settings,
            before_k3s(host, options, settings, registry)?,
            options.panic,
            host,
            registry,
            &flags,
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
    // The proxy the cluster's Jobs reach the internet through, as this host does; Rancher Desktop proxies its own.
    let proxy = host
        .proxy
        .as_ref()
        .filter(|_| !rancher_desktop)
        .map(|proxy| {
            let path = settings.dirs.cache.join("proxy-values.json");
            steps.push(proxy.chart_values(path.clone()));
            (path, proxy)
        });
    steps.extend(chart_steps(
        &installed,
        chart,
        options,
        proxy.as_ref().map(|(path, proxy)| (path.as_path(), *proxy)),
        (!cpu).then(|| match options.device_groups.as_slice() {
            [] => host.render_gid.filter(|_| k3s).into_iter().collect(),
            groups => groups.to_vec(),
        }),
        host.gpu_memory_mib.filter(|_| k3s && !cpu),
    ));
    Ok((Plan(steps), installed))
}

/// Before K3s starts on its server: the registry's CA, made unless it's there, and K3s's
/// registries.yaml naming the registry at `registry`, `options.registry_host` or `host`'s address,
/// on the port the file names already, else the chart's, so a later join needs no restart of the
/// server; then the image archive for K3s to import, if any;
/// then this host's GPU isolation, as `options` asks.
fn before_k3s(
    host: &Host,
    options: &Options,
    settings: &Settings,
    registry: &str,
) -> Result<Vec<Step>, String> {
    // Hosts that joined pull from the port registries.yaml names, an earlier release's default among them.
    let port = host
        .registries
        .text
        .as_deref()
        .and_then(|text| registry_of(text).ok())
        .and_then(|named| named.rsplit_once(':')?.1.parse::<u16>().ok())
        .unwrap_or(REGISTRY_PORT);
    let registry = format!("{registry}:{port}");
    let mut ca = Run::root(["install", "-D", "-m", "0644", "/dev/stdin", REGISTRY_CA]);
    ca.stdin = Some(Input::File(settings.dirs.config.join(CA_CERT)));
    let mut steps = vec![
        Step::RegistryCa(settings.dirs.config.clone()),
        Step::Run(ca),
    ];
    steps.extend(registries_steps(&host.registries, &registry)?);
    if let Some(archive) = &options.image_archive {
        let mut import = Run::root(["install", "-D", "-m", "0600", "/dev/stdin", GATEWAY_ARCHIVE]);
        import.stdin = Some(Input::File(archive.clone()));
        steps.push(Step::Run(import));
    }
    if options.gpu_isolation == GpuIsolation::Off
        && host.gpu_isolation_rule == GpuRule::Ours
        && host.k3s != K3sHere::None
    {
        let kubeconfig = settings.dirs.cache.join("k3s-gpu-isolation.yaml");
        let mut copy = Run::root(["cat", K3S_KUBECONFIG]);
        copy.stdout = Some(kubeconfig.clone());
        steps.extend([Step::Run(copy), Step::NoLemonadeHere(kubeconfig)]);
    }
    steps.extend(
        options
            .gpu_isolation
            .steps(&host.gpus, host.gpu_isolation_rule)?,
    );
    Ok(steps)
}

/// AMD's GPU device plugin, its chart and image at their pins, in kube-system on the cluster
/// `installed` reaches; with `no_k3s`, on a cluster l8s didn't make, only where none runs.
pub fn device_plugin_steps(installed: &Settings, no_k3s: bool) -> Vec<Step> {
    let archive = installed
        .dirs
        .cache
        .join(format!("amd-gpu-{DEVICE_PLUGIN_VERSION}.tgz"));
    let fetch = Run::new(
        ["curl", "-fsSL"]
            .into_iter()
            .chain(CURL_RETRY_FLAGS)
            .chain(["--create-dirs", "-o"])
            .map(str::to_owned)
            .chain([
                archive.display().to_string(),
                format!(
                    "https://github.com/ROCm/k8s-device-plugin/releases/download/amd-gpu-helm-{DEVICE_PLUGIN_VERSION}/amd-gpu-{DEVICE_PLUGIN_VERSION}.tgz"
                ),
            ]),
    );
    let install = helm(
        installed,
        [
            "upgrade".to_owned(),
            "--install".to_owned(),
            DEVICE_PLUGIN_RELEASE.to_owned(),
            archive.display().to_string(),
            "--set".to_owned(),
            format!("dp.image.tag={DEVICE_PLUGIN_IMAGE_TAG}"),
            "--labels".to_owned(),
            format!("{INSTALLED_BY}=l8s"),
        ],
        "kube-system",
    );
    // A cluster l8s didn't make may run its own plugin, which a second would contend with, so l8s
    // decides before it fetches anything.
    if no_k3s {
        return vec![Step::Kube(Kube::DevicePlugin(Box::new(DevicePlugin {
            fetch,
            archive,
            sha256: DEVICE_PLUGIN_CHART_SHA256,
            install,
        })))];
    }
    vec![
        Step::Run(fetch),
        Step::Check {
            path: archive,
            sha256: DEVICE_PLUGIN_CHART_SHA256,
        },
        Step::Helm(install),
    ]
}

/// Refuses `options` this host can't install: K3s or Rancher Desktop off Linux and Windows, Rancher
/// Desktop off x86-64, K3s off x86-64 but on the CPU, since Lemonade's GPU builds are x86-64 only;
/// and settings for a K3s l8s doesn't install here.
fn refuse_what_doesnt_apply(host: &Host, options: &Options) -> Result<(), String> {
    let k3s = !options.no_k3s && host.os == Os::Linux;
    if host.os == Os::Other && !options.no_k3s {
        return Err("l8s installs K3s on Linux and Rancher Desktop on Windows; here, pass --no-k3s to install on the cluster your kubeconfig reaches".to_owned());
    }
    if !options.no_k3s && host.arch != "x86_64" && !(host.os == Os::Linux && options.cpu) {
        return Err(format!(
            "l8s installs Rancher Desktop only on an x86-64 host, and K3s on another, such as this {} one, only with --cpu, since Lemonade's GPU builds are x86-64 only; or pass --no-k3s to install on the cluster your kubeconfig reaches",
            host.arch
        ));
    }
    if options.panic == Panic::Hang && !k3s {
        return Err("--no-panic-reboot sets up the kubelet of the K3s l8s installs on Linux, and this install runs none".to_owned());
    }
    if options.audit_days.is_some() && !k3s {
        return Err("--audit-days sets the audit log of the K3s l8s installs on Linux, and this install runs none".to_owned());
    }
    if options.gpu_isolation == GpuIsolation::Off && !k3s {
        return Err(NOT_HERE.to_owned());
    }
    if options.image_archive.is_some() && !k3s {
        return Err("--image-archive loads an image into the K3s l8s installs on Linux; load it into your cluster yourself, as CONTRIBUTING's Run it from a clone shows".to_owned());
    }
    if k3s && host.k3s == K3sHere::NoServer {
        return Err(format!(
            "K3s is on this host ({K3S_DATA} or {K3S_BINARY} exists), but not a K3s server l8s can read ({K3S_KUBECONFIG} doesn't), as on a host l8s join added: install on the cluster your kubeconfig reaches with l8s install --no-k3s, or remove K3s with sudo k3s-agent-uninstall.sh, which deletes its pods and data, and run l8s install again"
        ));
    }
    Ok(())
}

/// With `device_groups`, the device plugin and Lemonade on the GPU, else on the CPU, and the
/// chart, on the cluster `installed` reaches; empty groups keep the release's own, and on the GPU,
/// the release's `devices` and `backend` stay, such as a GPU named by product, else the chart's.
/// `gpu_memory_mib` is the GPU memory the chart checks the engines against; `proxy`, the proxy and
/// its values file, which Helm reads first.
fn chart_steps(
    installed: &Settings,
    chart: String,
    options: &Options,
    proxy: Option<(&Path, &Proxy)>,
    device_groups: Option<Vec<u32>>,
    gpu_memory_mib: Option<u64>,
) -> Vec<Step> {
    // The version, a release Helm holds pending, and the namespace's Pod Security first, so a
    // cluster l8s refuses gets nothing; then the namespace and definitions the upgrade's dry run
    // needs, and only once it fits, the device plugin and the proxy's Secret.
    let mut steps = vec![
        Step::Kube(Kube::WaitNode),
        Step::Kube(Kube::KubernetesVersion),
        Step::Release(None),
        Step::Kube(Kube::Namespace(installed.namespace.clone())),
    ];
    steps.extend(crd_steps(
        installed,
        &chart,
        installed.chart_version.as_ref(),
    ));
    let mut fitted = if device_groups.is_some() {
        device_plugin_steps(installed, options.no_k3s)
    } else {
        Vec::new()
    };
    fitted.extend(proxy.and_then(|(_, proxy)| proxy.secret(&installed.namespace)));
    // crd_steps applied the definitions; Helm's own apply on a first install would drop a CRD chart's ownership of them.
    let mut chart_args = vec![
        "upgrade".to_owned(),
        "--install".to_owned(),
        "--skip-crds".to_owned(),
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
    if let Some(image) = &options.lemonade_image {
        set("slimImage", json!(image));
    }
    let cpu = device_groups.is_none();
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
    // A file, not --set-json, so the values files given after it can still set engineParallel; one
    // for each release, as another's install may run at once. A namespace's name holds no dot.
    let cpu = cpu.then(|| {
        let path = installed.dirs.cache.join(format!(
            "cpu-values.{}.{}.json",
            installed.namespace, installed.release
        ));
        steps.push(Step::CpuSlots(path.clone()));
        path
    });
    chart_args.extend(
        cpu.iter()
            .map(PathBuf::as_path)
            .chain(proxy.map(|(values, _)| values))
            .chain(options.values.iter().map(PathBuf::as_path))
            .flat_map(|file| ["-f".to_owned(), file.display().to_string()]),
    );
    let upgrade = helm(installed, chart_args, &installed.namespace);
    steps.push(Step::Fits(Box::new(Fits::before(
        &upgrade,
        local_disk(installed),
    ))));
    steps.extend(fitted);
    steps.push(Step::Helm(upgrade));
    steps.extend(rollout_steps(installed));
    steps
}

/// The directory whose disk the models' volume takes, on the K3s l8s installed on this host, which
/// `installed` reaches through l8s's own kubeconfig.
fn local_disk(installed: &Settings) -> Option<PathBuf> {
    (installed.kubeconfig.as_deref() == Some(&installed.dirs.config.join("kubeconfig")))
        .then(|| PathBuf::from(K3S_STORAGE))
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
fn crd_steps(installed: &Settings, chart: &str, version: Option<&String>) -> [Step; 3] {
    let crds = installed.dirs.cache.join("crds.yaml");
    let metadata = installed.dirs.cache.join("chart.yaml");
    let show = |what: &str, to: &Path| {
        let mut args = vec!["show".to_owned(), what.to_owned(), chart.to_owned()];
        if let Some(version) = version {
            args.extend(["--version".to_owned(), version.clone()]);
        }
        let mut show = helm(installed, args, &installed.namespace);
        show.stdout = Some(to.to_path_buf());
        Step::Helm(show)
    };
    [
        show("crds", &crds),
        // The chart's own version, which --version leaves out for a chart named by its path.
        show("chart", &metadata),
        Step::Kube(Kube::Crds {
            path: crds,
            chart: metadata,
        }),
    ]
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
/// isn't the one the install would make, so `helm status` never runs then. config.json pins no
/// context for the K3s l8s installs, so a kubeconfig there with a pinned context, as `--no-k3s`
/// leaves, is another cluster's. With `bootstrap`, a cluster Helm can't connect to counts as no
/// release, as `found` says.
fn on_release(
    options: &Options,
    settings: &Settings,
    k3s_server: &Path,
    bootstrap: bool,
) -> Result<bool, String> {
    let uninstalled = settings.file.context.is_none()
        && settings.kubeconfig.as_deref()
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
    let (flag, does) = if options.values.is_empty() {
        ("--several-hosts", "only switches it to several hosts")
    } else {
        ("--values", "only upgrades it with those files")
    };
    if options.panic == Panic::Hang {
        return Err(format!(
            "release {} exists, so l8s install {flag} {does} and leaves K3s as it is; run l8s install --no-panic-reboot without {flag} to keep the host from rebooting on a kernel panic",
            settings.release
        ));
    }
    if options.audit_days.is_some() {
        return Err(format!(
            "release {} exists, so l8s install --values only upgrades it with those files and leaves K3s as it is; run l8s install --audit-days without --values to change how long the audit log keeps",
            settings.release
        ));
    }
    if !options.models.is_empty()
        || options.cpu
        || options.gateway_image.is_some()
        || options.lemonade_image.is_some()
        || options.image_archive.is_some()
        || !options.device_groups.is_empty()
    {
        return Err(format!(
            "release {} exists, so l8s install {flag} {does}; give its other settings in a values file, or run l8s install without {flag}",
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
    // A release Helm holds pending first, before the definitions change.
    let mut steps = vec![Step::Release(None)];
    steps.extend(crd_steps(
        settings,
        &chart.reference,
        chart.version.as_ref(),
    ));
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
    let upgrade = helm(settings, args, &settings.namespace);
    steps.push(Step::Fits(Box::new(Fits::before(
        &upgrade,
        local_disk(settings),
    ))));
    steps.push(Step::HelmUpgrade(upgrade));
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

    /// The models and engines in `current`, a release's values, that `given` values drop, by name,
    /// since Helm replaces a list a values file gives, as the grow's last upgrade takes them.
    pub fn dropped(current: &Value, given: &Value) -> Self {
        let names = |values: &Value, key: &str| -> Vec<String> {
            values
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    item.as_str()
                        .or_else(|| item.get("name").and_then(Value::as_str))
                })
                .map(str::to_owned)
                .collect()
        };
        let dropped = |key: &str| -> Vec<String> {
            if given.get(key).is_none() {
                return Vec::new();
            }
            let kept = names(given, key);
            let mut gone: Vec<String> = names(current, key)
                .into_iter()
                .filter(|name| !kept.contains(name))
                .collect();
            gone.sort();
            gone.dedup();
            gone
        };
        Self {
            models: dropped("models"),
            engines: dropped("engines"),
        }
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

/// Refuses a release Helm holds as `pending-install`, `pending-upgrade`, or `pending-rollback`,
/// from a run that stopped partway, saying how to free it; Helm itself only says "another
/// operation (install/upgrade/rollback) is in progress".
///
/// With `k3s_here`, a copy of the K3s server's own kubeconfig, it reads the release through that
/// copy, which goes with a refusal, and the commands that free it reach K3s through its own
/// kubeconfig, as root.
pub fn check_release(settings: &Settings, k3s_here: Option<&Path>) -> Result<(), String> {
    let read = k3s_here.map_or_else(
        || settings.clone(),
        |copy| Settings {
            kubeconfig: Some(copy.to_owned()),
            context: None,
            ..settings.clone()
        },
    );
    let checked = (|| {
        let status = match helm_output(&read, &["status", &read.release, "-o", "json"]) {
            Ok(status) => status,
            Err(e) if e.contains("release: not found") => return Ok(()),
            Err(e) => return Err(e),
        };
        let status: Value =
            serde_json::from_str(&status).map_err(|e| format!("helm status: {e}"))?;
        let state = status
            .pointer("/info/status")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !matches!(
            state,
            "pending-install" | "pending-upgrade" | "pending-rollback" | "uninstalling"
        ) {
            return Ok(());
        }
        let history: Vec<Value> = helm_output(&read, &["history", &read.release, "-o", "json"])
            .ok()
            .and_then(|history| serde_json::from_str(&history).ok())
            .unwrap_or_default();
        Err(match k3s_here {
            Some(_) => {
                let k3s = Settings {
                    kubeconfig: Some(PathBuf::from(K3S_KUBECONFIG)),
                    context: None,
                    ..settings.clone()
                };
                release_advice(state, &history, &k3s, true)
            }
            None => release_advice(state, &history, settings, false),
        })
    })();
    if let (Err(_), Some(copy)) = (&checked, k3s_here) {
        let _ = fs::remove_file(copy);
    }
    checked
}

/// What to say of a release Helm holds as `state`, such as `pending-upgrade`, with `history`, its
/// revisions as `helm history -o json` lists them: how to free it, by the last revision Helm
/// deployed, since a bare `helm rollback` returns to the one before the current, which after a
/// stopped rollback can be the upgrade that failed. Each command reaches the cluster `settings`
/// does, through its kubeconfig and context, as l8s's own Helm does; with `root`, through sudo.
pub fn release_advice(state: &str, history: &[Value], settings: &Settings, root: bool) -> String {
    let (release, namespace) = (settings.release.as_str(), settings.namespace.as_str());
    let helm = |args: &[&str]| {
        let mut run = helm(settings, args.iter().copied(), namespace);
        run.root = root;
        run.to_string()
    };
    let deployed = history
        .iter()
        .rev()
        .find(|revision| revision["status"] == "deployed")
        .and_then(|revision| revision["revision"].as_i64());
    let free = match (state, deployed) {
        ("uninstalling", _) => format!(
            "finish the uninstall with {}, which keeps the models' volume",
            helm(&["uninstall", release])
        ),
        ("pending-upgrade" | "pending-rollback", Some(revision)) => format!(
            "return it to revision {revision}, the last Helm deployed, with {}, which starts Lemonade again if the upgrade stopped it",
            helm(&["rollback", release, &revision.to_string()])
        ),
        ("pending-upgrade" | "pending-rollback", None) => format!(
            "return it to the revision you mean, from {}, with {} <revision>",
            helm(&["history", release]),
            helm(&["rollback", release])
        ),
        _ => format!(
            "remove it with {}, which keeps the models' volume",
            helm(&["uninstall", release])
        ),
    };
    format!(
        "Helm holds release {release} in {namespace} as {state}: an install, upgrade, rollback, or uninstall stopped partway, as when it was killed, and Helm changes no release it holds so. Unless another l8s install or helm command is running on it now, {free}, then run l8s install again"
    )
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
/// such as `INSTALL_K3S_EXEC`, installing K3s `version`; with `deadline`, stopped after it; with
/// `proxy`, the proxy and what to reach directly, which the script passes on to K3s.
pub fn k3s_steps(
    settings: &Settings,
    version: &str,
    before: impl IntoIterator<Item = Step>,
    variables: &[String],
    deadline: Option<(Duration, &'static str)>,
    proxy: Option<(&Proxy, &[&str])>,
) -> Vec<Step> {
    let script = settings.dirs.cache.join("k3s-install.sh");
    let mut steps = vec![Step::Run(Run::new(
        ["curl", "-fsSL"]
            .into_iter()
            .chain(CURL_RETRY_FLAGS)
            .chain(["--create-dirs", "-o"])
            .map(str::to_owned)
            .chain([
                script.display().to_string(),
                format!("https://raw.githubusercontent.com/k3s-io/k3s/{K3S_VERSION}/install.sh"),
            ]),
    ))];
    steps.extend(before);
    steps.push(root_file(
        &format!("{K3S_CURL_HOME}/.curlrc"),
        "0644",
        CURL_RETRIES,
        "curl's retries for K3s's install script: 5, after any error, each connect at most 20 s, and a transfer under 1 KiB/s for 20 s stopped",
    ));
    let shell = match proxy {
        Some((proxy, direct)) => {
            steps.push(proxy.k3s_env(direct));
            // The proxy's settings reach the script from a file only root reads, never the command line.
            vec![
                "sh".to_owned(),
                "-c".to_owned(),
                format!("set -a && . {K3S_PROXY_ENV} && set +a && exec sh -s -"),
            ]
        }
        None => ["sh", "-s", "-"].map(str::to_owned).to_vec(),
    };
    let mut run = Run::root(
        [
            "env".to_owned(),
            format!("CURL_HOME={K3S_CURL_HOME}"),
            format!("INSTALL_K3S_VERSION={version}"),
        ]
        .into_iter()
        .chain(variables.iter().cloned())
        .chain(shell),
    );
    run.stdin = Some(Input::File(script));
    run.stdin_sha256 = Some(K3S_INSTALL_SH_SHA256);
    run.deadline = deadline;
    steps.push(Step::Run(run));
    steps
}

/// Reads the K3s server already here, through a copy of its own kubeconfig, and stops if Helm
/// holds the release there pending, or K3s's installer, with the flags for `panic`, would change
/// it past what it can take: before the installer restarts it.
fn k3s_here_steps(settings: &Settings, flags: Vec<String>) -> [Step; 3] {
    let here = settings.dirs.cache.join("k3s-here.yaml");
    let mut copy = Run::root(["cat", K3S_KUBECONFIG]);
    copy.stdout = Some(here.clone());
    [
        Step::Run(copy),
        Step::Release(Some(here.clone())),
        Step::K3sHere {
            kubeconfig: here,
            flags,
        },
    ]
}

/// The flags K3s's installer gives the K3s server: its own, with an audit log kept `audit_days`,
/// the kubelet's for `panic`, and the networks. The log keeps as many files as twice an idle
/// install's days fill.
fn k3s_server_flags(panic: Panic, audit_days: u32) -> Vec<String> {
    let backups = (audit_days * AUDIT_MB_A_DAY * 2).div_ceil(AUDIT_FILE_MB);
    K3S_SERVER_ARGS
        .lines()
        .map(|flag| {
            if flag.starts_with("--kube-apiserver-arg=audit-log-maxage=") {
                format!("--kube-apiserver-arg=audit-log-maxage={audit_days}")
            } else if flag.starts_with("--kube-apiserver-arg=audit-log-maxbackup=") {
                format!("--kube-apiserver-arg=audit-log-maxbackup={backups}")
            } else {
                flag.to_owned()
            }
        })
        .chain(panic.kubelet_flags().split(' ').map(str::to_owned))
        .chain(K3S_NETWORKS.split(' ').map(str::to_owned))
        .collect()
}

/// The API server's audit policy, which leaves out the watches of `settings`' release's gateway.
fn audit_policy(settings: &Settings) -> String {
    AUDIT_POLICY
        .replace(
            AUDIT_GATEWAY,
            &format!(
                "system:serviceaccount:{}:{}-gateway",
                settings.namespace, settings.release
            ),
        )
        .replace(
            AUDIT_NAMESPACES,
            &format!(r#"namespaces: ["{}", ""]"#, settings.namespace),
        )
}

/// K3s's install script, as root, for the K3s server with `flags`, with `before` it, such as the
/// registry's files and an image for K3s to import, and the files its kubelet and API server read;
/// behind a proxy, K3s reaches `registry`, the registry's host, directly.
fn k3s_server_steps(
    settings: &Settings,
    before: Vec<Step>,
    panic: Panic,
    host: &Host,
    registry: &str,
    flags: &[String],
) -> Vec<Step> {
    let server_files = [
        Step::Run(Run::root([
            "install",
            "-d",
            "-m",
            "0700",
            K3S_SERVER,
            &format!("{K3S_SERVER}/logs"),
        ])),
        root_file(
            K3S_AUDIT_POLICY,
            "0600",
            audit_policy(settings),
            "the API server's audit policy: each request's metadata, never its body; no Leases, nor the gateway's watches",
        ),
        root_file(
            K3S_ADMISSION,
            "0600",
            ADMISSION,
            "admission: restricted Pod Security outside kube-system, and at most 5,000 events a second",
        ),
    ];
    k3s_steps(
        settings,
        K3S_VERSION,
        before
            .into_iter()
            .chain(kernel_record(host.kernel_before.as_deref()))
            .chain(panic.steps("k3s", host.panic_unit))
            .chain(server_files),
        // A K3s of the same version restarts only when forced, and its containerd reads
        // registries.yaml only as it starts.
        &[
            format!("INSTALL_K3S_EXEC={}", flags.join(" ")),
            "INSTALL_K3S_FORCE_RESTART=true".to_owned(),
        ],
        None,
        host.proxy
            .as_ref()
            .map(|proxy| (proxy, std::slice::from_ref(&registry))),
    )
}

/// Root writes `text` to `path` with `mode`, which the plan names as `shown`.
pub fn root_file(
    path: &str,
    mode: &str,
    text: impl Into<String>,
    shown: impl Into<String>,
) -> Step {
    let mut run = Run::root(["install", "-D", "-m", mode, "/dev/stdin", path]);
    run.stdin = Some(Input::Bytes {
        bytes: text.into().into_bytes(),
        shown: shown.into(),
    });
    Step::Run(run)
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

/// Whether the release `installed` names runs the gateway; where l8s can't read it, once the
/// install succeeded, as with a dropped connection, the chart's default, that it does.
async fn has_gateway(installed: &Settings) -> bool {
    let Ok(client) = installed.client(false).await else {
        return true;
    };
    Api::<Deployment>::namespaced(client, &installed.namespace)
        .get_opt(&format!("{}-gateway", installed.release))
        .await
        .map_or(true, |found| found.is_some())
}

/// What to do once l8s installed the release on `os`: with the gateway, give alice a key and say
/// hello to `model`, as the Quickstart's Say hello does, and connect an app; without it, as Helm's
/// notes say.
pub fn next_steps(os: Os, model: Option<&str>, gateway: bool) -> String {
    let docs = format!(
        "https://github.com/lemonade-sdk/lemonnetes/blob/{}/docs/playbooks",
        RELEASE_VERSION.map_or_else(|| "main".to_owned(), |v| format!("v{v}"))
    );
    if !gateway {
        return format!(
            "l8s: installed, without the gateway. Helm's notes above say how to reach Lemonade through a port-forward with its API key: {docs}/lemonade-on-kubernetes.md#run-it-without-the-gateway\n"
        );
    }
    let hello = |model: &str| {
        format!(r#"{{"model": "{model}", "messages": [{{"role": "user", "content": "Hello"}}]}}"#)
    };
    let mut text = String::from(
        "l8s: installed. Give alice a key, load the gateway's URL and certificate, and say hello:\n",
    );
    let commands: Vec<String> = if os == Os::Windows {
        let mut commands = vec![
            "l8s user add alice".to_owned(),
            "$env:L8S_KEY = l8s key create --user alice".to_owned(),
            "l8s env | Invoke-Expression".to_owned(),
        ];
        if let Some(model) = model {
            commands.extend([
                format!("Set-Content hello.json '{}'", hello(model)),
                r#"curl.exe --ssl-revoke-best-effort --cacert $env:L8S_CA --variable '%OPENAI_API_KEY' --expand-header 'Authorization: Bearer {{OPENAI_API_KEY}}' "$env:OPENAI_BASE_URL/chat/completions" -H "Content-Type: application/json" --data-binary "@hello.json""#.to_owned(),
            ]);
        }
        commands
    } else {
        let mut commands = vec![
            "l8s user add alice".to_owned(),
            "export L8S_KEY=$(l8s key create --user alice)".to_owned(),
            r#"eval "$(l8s env)""#.to_owned(),
        ];
        if let Some(model) = model {
            commands.extend([
                format!("echo '{}' > hello.json", hello(model)),
                r#"printf 'Authorization: Bearer %s\n' "$OPENAI_API_KEY" | curl --cacert "$L8S_CA" "$OPENAI_BASE_URL/chat/completions" -H @- -H "Content-Type: application/json" -d @hello.json"#.to_owned(),
            ]);
        }
        commands
    };
    for command in commands {
        let _ = writeln!(text, "  {command}");
    }
    if model.is_none() {
        let _ = writeln!(
            text,
            "l8s: Lemonade serves only declared models: l8s models catalog lists them, and l8s models add <name> declares one."
        );
    }
    let _ = writeln!(
        text,
        "l8s: any OpenAI-compatible app takes the same URL, key, and certificate: {docs}/connect-apps.md"
    );
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Dirs, Flags, RELEASED_CHART};
    use crate::plan::{golden, quote};
    use crate::registry::registries_yaml;
    use crate::test_support::FORK;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(unix)]
    #[test]
    fn a_first_install_narrates_helm_s_install_of_the_release_alone() {
        let (planned, installed) = plan(
            &linux(),
            &Options::default(),
            &linux_settings(local_chart()),
            None,
        )
        .unwrap();
        let narrated: Vec<String> = planned
            .0
            .iter()
            .filter(|step| step.upgrades(&installed.release))
            .map(ToString::to_string)
            .collect();
        assert_eq!(narrated.len(), 1, "{narrated:?}");
        assert!(
            narrated[0].starts_with("helm upgrade --install --skip-crds lemonade "),
            "{narrated:?}"
        );
    }

    #[test]
    fn audit_days_take_the_full_install_not_the_one_for_hosts_alone() {
        assert!(Options::default().serves_hosts_alone());
        let days = Options {
            audit_days: Some(30),
            ..Options::default()
        };
        assert!(!days.serves_hosts_alone());
    }

    #[cfg(unix)]
    #[test]
    fn a_pending_release_stops_the_plan_before_it_changes_the_cluster() {
        // What changes the cluster, or, as the check before the upgrade's dry run, meets Helm's
        // own refusal of a pending release first.
        let changes = |step: &Step| match step {
            Step::Kube(
                Kube::Namespace(_)
                | Kube::Crds { .. }
                | Kube::ProxySecret { .. }
                | Kube::DevicePlugin(_),
            )
            | Step::Fits(_)
            | Step::HelmUpgrade(_) => true,
            Step::Helm(run) => run.argv.get(1).is_some_and(|a| a == "upgrade"),
            _ => false,
        };
        let (installing, _) = plan(
            &linux(),
            &Options::default(),
            &linux_settings(local_chart()),
            None,
        )
        .unwrap();
        let upgrading = upgrade_with(
            &linux_settings(released()),
            None,
            std::iter::empty::<String>(),
        )
        .unwrap();
        for planned in [&installing, &upgrading] {
            let release = planned.0.iter().position(|s| matches!(s, Step::Release(_)));
            let change = planned.0.iter().position(changes);
            assert!(release.is_some() && release < change, "{planned}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn models_memory_and_prerequisites_are_checked_before_the_device_plugin_and_the_proxy_s_secret()
    {
        let host = Host {
            proxy: Some(proxy()),
            ..linux()
        };
        for no_k3s in [false, true] {
            let options = Options {
                no_k3s,
                ..Options::default()
            };
            let (planned, _) = plan(&host, &options, &linux_settings(local_chart()), None).unwrap();
            let at = |found: &dyn Fn(&Step) -> bool| planned.0.iter().position(found);
            let fits = at(&|s| matches!(s, Step::Fits(_)));
            // The dry run renders into the namespace, with the chart's kinds defined.
            let needed = [
                at(&|s| matches!(s, Step::Kube(Kube::Namespace(_)))),
                at(&|s| matches!(s, Step::Kube(Kube::Crds { .. }))),
            ];
            let after = [
                at(&|s| {
                    matches!(s, Step::Kube(Kube::DevicePlugin(_)))
                        || matches!(s, Step::Helm(run) if run.argv.iter().any(|a| a == DEVICE_PLUGIN_RELEASE))
                }),
                at(&|s| matches!(s, Step::Kube(Kube::ProxySecret { .. }))),
            ];
            assert!(
                fits.is_some()
                    && needed.iter().all(|n| n.is_some() && *n < fits)
                    && after.iter().all(|a| a.is_some() && *a > fits),
                "{planned}"
            );
        }
    }

    #[test]
    fn an_install_ends_with_the_quickstart_s_commands_for_a_key_and_a_hello() {
        let quickstart = include_str!("../../../docs/playbooks/quickstart.md");
        for os in [Os::Linux, Os::Windows] {
            let text = next_steps(os, Some("Qwen3-4B-Instruct-2507-GGUF"), true);
            let commands: Vec<&str> = text
                .lines()
                .filter_map(|line| line.strip_prefix("  "))
                .collect();
            assert_eq!(commands.len(), 5, "{text}");
            for command in commands {
                assert!(
                    quickstart.lines().any(|line| line == command),
                    "the Quickstart's Say hello doesn't run: {command}"
                );
            }
            assert!(
                text.ends_with("/docs/playbooks/connect-apps.md\n"),
                "{text}"
            );
        }
        let unmodeled = next_steps(Os::Linux, None, true);
        assert!(
            unmodeled.contains("\n  eval \"$(l8s env)\"\nl8s: Lemonade serves only declared models: l8s models catalog lists them"),
            "{unmodeled}"
        );
        assert!(
            next_steps(Os::Linux, None, false)
                .contains("Helm's notes above say how to reach Lemonade through a port-forward")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_install_that_succeeded_still_says_its_next_steps_when_the_api_server_doesn_t_answer()
     {
        let dir = std::env::temp_dir().join(format!("l8s-next-steps-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        fs::write(
            &kubeconfig,
            "apiVersion: v1\nkind: Config\nclusters:\n- name: gone\n  cluster: {server: \"https://127.0.0.1:1\"}\ncontexts:\n- name: gone\n  context: {cluster: gone, user: alice}\ncurrent-context: gone\nusers:\n- name: alice\n  user: {token: not-a-token}\n",
        )
        .unwrap();
        let installed = settings(
            Flags {
                kubeconfig: Some(kubeconfig),
                ..Flags::default()
            },
            "/home/alice/.config/l8s",
            "/home/alice/.cache/l8s",
        );
        let said = Options::default().next_steps(&installed).await;
        fs::remove_dir_all(&dir).unwrap();
        assert!(said.contains("\n  l8s user add alice\n"), "{said}");
    }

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

    #[test]
    fn the_kernel_s_settings_before_the_kubelet_s_are_read_from_proc_sys_unless_a_kubelet_was_there()
     {
        let root = std::env::temp_dir().join(format!("l8s-kernel-before-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let file = root.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        for (path, value) in [
            ("vm/panic_on_oom", "0\n"),
            ("vm/overcommit_memory", "2\n"),
            ("kernel/panic", "0\n"),
            ("kernel/panic_on_oops", "0\n"),
            ("kernel/keys/root_maxkeys", "200\n"),
            ("kernel/keys/root_maxbytes", "20000\n"),
        ] {
            write(&format!("proc/sys/{path}"), value);
        }
        write("proc/1/cmdline", "/sbin/init\0splash\0");
        assert_eq!(
            kernel_before(&root).as_deref(),
            Some(
                "vm.panic_on_oom=0\nvm.overcommit_memory=2\nkernel.panic=0\nkernel.panic_on_oops=0\nkernel.keys.root_maxkeys=200\nkernel.keys.root_maxbytes=20000\n"
            )
        );
        write("proc/sys/kernel/panic", "10\n");
        assert_eq!(
            kernel_before(&root).as_deref(),
            Some(
                "vm.panic_on_oom=0\nvm.overcommit_memory=2\nkernel.panic=10\nkernel.panic_on_oops=0\nkernel.keys.root_maxkeys=200\nkernel.keys.root_maxbytes=20000\n"
            )
        );
        // As a kubelet left them, after k3s-uninstall.sh and no reboot.
        write("proc/sys/kernel/panic_on_oops", "1\n");
        assert_eq!(kernel_before(&root).as_deref(), Some(KERNEL_DEFAULTS));
        write("proc/sys/kernel/panic", "0\n");
        write("proc/sys/kernel/panic_on_oops", "0\n");
        write("proc/4242/cmdline", "k3s server\0\0\0");
        assert_eq!(kernel_before(&root).as_deref(), Some(KERNEL_DEFAULTS));
        fs::remove_dir_all(root.join("proc/4242")).unwrap();
        write("usr/local/bin/k3s", "");
        assert_eq!(kernel_before(&root).as_deref(), Some(KERNEL_DEFAULTS));
        write("etc/sysctl.d/90-kubelet.conf", KUBELET_SYSCTLS);
        assert_eq!(kernel_before(&root), None);
        fs::remove_file(root.join("etc/sysctl.d/90-kubelet.conf")).unwrap();
        write("etc/sysctl.d/90-kubelet.conf.before", KERNEL_DEFAULTS);
        assert_eq!(kernel_before(&root), None);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_kubelet_k3s_or_rke2_is_found_by_its_command() {
        let proc = std::env::temp_dir().join(format!("l8s-proc-{}", std::process::id()));
        let process = |pid: &str, args: &[&str]| {
            let dir = proc.join(pid);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("cmdline"), args.join("\0") + "\0").unwrap();
        };
        process("1", &["/sbin/init"]);
        process("17", &["/usr/bin/kubelet-wrapper", "kubelet"]);
        fs::create_dir_all(proc.join("self")).unwrap();
        assert_eq!(kubelet_runs(&proc), None);
        process(
            "4242",
            &[
                "/var/lib/rancher/rke2/bin/kubelet",
                "--config=/var/lib/kubelet/config.yaml",
            ],
        );
        assert_eq!(
            kubelet_runs(&proc).as_deref(),
            Some("/var/lib/rancher/rke2/bin/kubelet (process 4242)")
        );
        fs::remove_dir_all(&proc).unwrap();
    }

    fn linux() -> Host {
        Host {
            os: Os::Linux,
            arch: "x86_64",
            login: "alice".to_owned(),
            render_gid: Some(992),
            panic_unit: false,
            gpus: Vec::new(),
            gpu_isolation_rule: GpuRule::Absent,
            kernel_before: Some(KERNEL_DEFAULTS.to_owned()),
            proxy: None,
            gpu_memory_mib: Some(64_042),
            address: Some("192.0.2.10".to_owned()),
            registries: Existing::default(),
            k3s: K3sHere::None,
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
            lemonade_image: Some("l8s-lemonade:dev".to_owned()),
            image_archive: Some(PathBuf::from("images.tar")),
            ..Options::default()
        };
        golden(
            "install-linux",
            &plan(&linux(), &options, &linux_settings(local_chart()), None)
                .unwrap()
                .0,
        );
    }

    fn halo() -> Vec<AmdGpu> {
        vec![AmdGpu {
            device: PathBuf::from("/sys/class/drm/card1/device"),
            partitions: Some(Ok(1)),
            cleaner: true,
        }]
    }

    #[cfg(unix)]
    #[test]
    fn an_install_isolates_each_gpu_that_can_from_now_and_from_each_boot_whatever_its_engines() {
        let host = Host {
            gpus: halo(),
            ..linux()
        };
        let options = Options {
            cpu: true,
            ..Options::default()
        };
        let planned = plan(&host, &options, &linux_settings(local_chart()), None)
            .unwrap()
            .0;
        golden("install-linux-gpu-isolation", &planned);
        assert!(
            planned.to_string().contains(&format!(
                "[sudo]  sudo install -D -m 0644 /dev/stdin {GPU_ISOLATION_RULE} < [a udev rule that sets amdgpu's enforce_isolation to 1, on each of a GPU's partitions, as it binds]\n  [sudo]  sudo tee /sys/class/drm/card1/device/enforce_isolation < [1]\n"
            )),
            "{planned}"
        );
        let off = Host {
            gpu_isolation_rule: GpuRule::Ours,
            ..host
        };
        let undone = plan(
            &off,
            &Options {
                gpu_isolation: GpuIsolation::Off,
                ..options
            },
            &linux_settings(local_chart()),
            None,
        )
        .unwrap()
        .0;
        golden("install-linux-no-gpu-isolation", &undone);
        assert!(
            undone.to_string().contains(&format!(
                "[sudo]  sudo tee /sys/class/drm/card1/device/enforce_isolation < [0]\n  [sudo]  sudo rm -f {GPU_ISOLATION_RULE}\n"
            )),
            "{undone}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn no_gpu_isolation_first_stops_while_a_lemonade_runs_on_the_k3s_here() {
        let off = Options {
            cpu: true,
            gpu_isolation: GpuIsolation::Off,
            ..Options::default()
        };
        let planned = |k3s, rule| {
            let host = Host {
                gpus: halo(),
                gpu_isolation_rule: rule,
                k3s,
                ..linux()
            };
            plan(&host, &off, &linux_settings(local_chart()), None)
                .unwrap()
                .0
                .0
        };
        let steps = planned(K3sHere::Server, GpuRule::Ours);
        let check = steps
            .iter()
            .position(|step| matches!(step, Step::NoLemonadeHere(_)))
            .expect("no check of the Lemonades here");
        // Through a copy of K3s's own kubeconfig, made first, since the one l8s keeps comes after
        // K3s's installer, which an earlier run may have stopped after.
        let kubeconfig = PathBuf::from("/home/alice/.cache/l8s/k3s-gpu-isolation.yaml");
        assert_eq!(steps[check], Step::NoLemonadeHere(kubeconfig.clone()));
        let Step::Run(copy) = &steps[check - 1] else {
            panic!("{}", steps[check - 1])
        };
        assert_eq!(
            (copy.root, copy.argv.join(" "), copy.stdout.as_ref()),
            (true, format!("cat {K3S_KUBECONFIG}"), Some(&kubeconfig))
        );
        let reset = steps
            .iter()
            .position(|step| step.to_string().contains("enforce_isolation < [0]"))
            .unwrap();
        assert!(check < reset);
        // With no K3s here, no Lemonade runs here; with no rule of l8s's, nothing is reset.
        for (k3s, rule) in [
            (K3sHere::None, GpuRule::Ours),
            (K3sHere::Server, GpuRule::Absent),
        ] {
            assert!(
                !planned(k3s, rule)
                    .iter()
                    .any(|step| matches!(step, Step::NoLemonadeHere(_)))
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_shared_machine_hangs_on_a_panic_with_a_unit_in_place_of_the_kernel_settings() {
        let options = Options {
            cpu: true,
            panic: Panic::Hang,
            ..Options::default()
        };
        let hang = plan(&linux(), &options, &linux_settings(local_chart()), None)
            .unwrap()
            .0;
        golden("install-linux-no-panic-reboot", &hang);
        let reboot = plan(
            &linux(),
            &Options {
                panic: Panic::Reboot,
                ..options
            },
            &linux_settings(local_chart()),
            None,
        )
        .unwrap()
        .0
        .to_string();
        assert!(!hang.to_string().contains("--protect-kernel-defaults"));
        assert!(!reboot.contains(NO_PANIC_REBOOT));
        assert!(reboot.contains("--protect-kernel-defaults --kubelet-arg"));
        let unit = no_panic_reboot_unit("k3s-agent");
        for line in [
            "After=k3s-agent.service",
            "PartOf=k3s-agent.service",
            "WantedBy=k3s-agent.service",
            "Type=oneshot",
            r#"if [ "$$(cat /proc/sys/kernel/panic)$$(cat /proc/sys/kernel/panic_on_oops)" != 00 ]; then sleep 2; z; exit; fi"#,
        ] {
            assert!(unit.contains(line), "{line}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_reinstall_without_no_panic_reboot_removes_its_unit_and_reboots_on_a_panic() {
        let host = Host {
            panic_unit: true,
            kernel_before: Some(KERNEL_DEFAULTS.to_owned()),
            ..linux()
        };
        let options = Options {
            cpu: true,
            ..Options::default()
        };
        let undone = plan(&host, &options, &linux_settings(local_chart()), None)
            .unwrap()
            .0;
        golden("install-linux-undo-no-panic-reboot", &undone);
        let undone = undone.to_string();
        let removed = undone
            .find("sudo rm -f /etc/systemd/system/l8s-no-panic-reboot.service")
            .unwrap();
        assert!(
            undone
                .find("sudo systemctl disable --now l8s-no-panic-reboot.service")
                .unwrap()
                < removed
        );
        assert!(removed < undone.find("sudo sysctl -p").unwrap());
        let kept = plan(
            &host,
            &Options {
                panic: Panic::Hang,
                ..options
            },
            &linux_settings(local_chart()),
            None,
        )
        .unwrap()
        .0
        .to_string();
        assert!(!kept.contains("disable --now"), "{kept}");
    }

    /// A sysfs tree under `root` with a DRM card per `(name, driver, isolation, cleaner)`.
    fn sysfs(root: &Path, cards: &[(&str, &str, Option<&str>, bool)]) -> PathBuf {
        let sysfs = root.join("sys");
        for (name, driver, isolation, cleaner) in cards {
            let device = sysfs.join("class/drm").join(name).join("device");
            fs::create_dir_all(&device).unwrap();
            let bound = sysfs.join("bus/pci/drivers").join(driver);
            fs::create_dir_all(&bound).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&bound, device.join("driver")).unwrap();
            if let Some(isolation) = isolation {
                fs::write(device.join("enforce_isolation"), isolation).unwrap();
            }
            if *cleaner {
                fs::write(device.join("run_cleaner_shader"), "").unwrap();
            }
        }
        sysfs
    }

    #[cfg(unix)]
    #[test]
    fn each_amdgpu_gpu_is_found_by_its_driver_and_isolated_if_it_can_be() {
        let root = std::env::temp_dir().join(format!("l8s-amdgpu-{}", std::process::id()));
        let sysfs = sysfs(
            &root,
            &[
                ("card0", "amdgpu", Some("0 0\n"), true),
                ("card1", "i915", None, false),
                ("card2", "amdgpu", None, false),
                ("card3", "amdgpu", Some("0\n"), false),
            ],
        );
        fs::create_dir_all(sysfs.join("class/drm/card0-DP-1")).unwrap();
        let gpus = AmdGpu::all(&sysfs);
        let card = |n: u8| sysfs.join(format!("class/drm/card{n}/device"));
        assert_eq!(
            gpus,
            [
                AmdGpu {
                    device: card(0),
                    partitions: Some(Ok(2)),
                    cleaner: true
                },
                AmdGpu {
                    device: card(2),
                    partitions: None,
                    cleaner: false
                },
                AmdGpu {
                    device: card(3),
                    partitions: Some(Ok(1)),
                    cleaner: false
                },
            ]
        );
        let shown = |steps: Result<Vec<Step>, String>| {
            steps.map(|steps| steps.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        let isolation = |n: u8| card(n).join("enforce_isolation").display().to_string();
        assert_eq!(
            shown(GpuIsolation::On.steps(&gpus, GpuRule::Absent)),
            Ok(vec![
                format!(
                    "sudo install -D -m 0644 /dev/stdin {GPU_ISOLATION_RULE} < [a udev rule that sets amdgpu's enforce_isolation to 1, on each of a GPU's partitions, as it binds]"
                ),
                format!("sudo tee {} < [1 1]", isolation(0)),
            ])
        );
        let note = gpu_isolation_note(&gpus).unwrap();
        assert!(
            note.contains(&format!("{}, {}", card(2).display(), card(3).display())),
            "{note}"
        );
        assert_eq!(gpu_isolation_note(&gpus[..1]), None);
        assert_eq!(
            shown(GpuIsolation::On.steps(&gpus[1..], GpuRule::Absent)),
            Ok(Vec::new())
        );
        // l8s's rule, perhaps an earlier one, is brought up to date even with no GPU to set now.
        assert_eq!(
            shown(GpuIsolation::On.steps(&gpus[1..], GpuRule::Ours)),
            Ok(vec![format!(
                "sudo install -D -m 0644 /dev/stdin {GPU_ISOLATION_RULE} < [a udev rule that sets amdgpu's enforce_isolation to 1, on each of a GPU's partitions, as it binds]"
            )])
        );
        assert_eq!(
            shown(GpuIsolation::Off.steps(&gpus, GpuRule::Ours)),
            Ok(vec![
                format!("sudo tee {} < [0 0]", isolation(0)),
                format!("sudo tee {} < [0]", isolation(3)),
                format!("sudo rm -f {GPU_ISOLATION_RULE}"),
            ])
        );
        for rule in [GpuRule::Absent, GpuRule::Foreign] {
            assert_eq!(shown(GpuIsolation::Off.steps(&gpus, rule)), Ok(Vec::new()));
        }
        // A file l8s didn't write in the rule's place stays as it is.
        assert_eq!(
            shown(GpuIsolation::On.steps(&gpus, GpuRule::Foreign)),
            Ok(vec![format!("sudo tee {} < [1 1]", isolation(0))])
        );
        // A setting that can't be read keeps the rule, for a run that can reset it.
        let unreadable = [AmdGpu {
            partitions: Some(Err("Permission denied".to_owned())),
            ..gpus[0].clone()
        }];
        assert!(
            GpuIsolation::Off
                .steps(&unreadable, GpuRule::Ours)
                .unwrap_err()
                .contains("l8s keeps")
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_the_rule_l8s_wrote_is_l8s_s_to_remove() {
        let root = std::env::temp_dir().join(format!("l8s-rule-{}", std::process::id()));
        let rule = root.join(GPU_ISOLATION_RULE.trim_start_matches('/'));
        fs::create_dir_all(rule.parent().unwrap()).unwrap();
        assert_eq!(GpuRule::at(&root), GpuRule::Absent);
        fs::write(&rule, GPU_ISOLATION_UDEV.lines().nth(1).unwrap()).unwrap();
        assert_eq!(GpuRule::at(&root), GpuRule::Foreign);
        fs::write(&rule, GPU_ISOLATION_UDEV).unwrap();
        assert_eq!(GpuRule::at(&root), GpuRule::Ours);
        // An earlier l8s's rule is l8s's too, to bring up to date or remove.
        fs::write(&rule, GPU_ISOLATION_UDEV_EARLIER).unwrap();
        assert_eq!(GpuRule::at(&root), GpuRule::Ours);
        // An admin's symlink holds the place even where it points to nothing.
        fs::remove_file(&rule).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("nowhere"), &rule).unwrap();
            assert_eq!(GpuRule::at(&root), GpuRule::Foreign);
            // l8s writes no symlink, so one is an admin's, whatever it points to.
            fs::write(root.join("target"), GPU_ISOLATION_UDEV).unwrap();
            fs::remove_file(&rule).unwrap();
            std::os::unix::fs::symlink(root.join("target"), &rule).unwrap();
            assert_eq!(GpuRule::at(&root), GpuRule::Foreign);
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn this_host_s_node_is_the_one_alone_k3s_annotates_with_its_hostname_and_running_pods_count() {
        let node = |name: &str, hostname: &str| -> Node {
            serde_json::from_value(
                json!({"metadata": {"name": name, "annotations": {"k3s.io/hostname": hostname}}}),
            )
            .unwrap()
        };
        let nodes = [
            node("host-1", "server"),
            node("host-2", "workstation"),
            node("host-3", "twin"),
            node("host-4", "twin"),
        ];
        assert_eq!(local_node(&nodes, "workstation").as_deref(), Some("host-2"));
        assert_eq!(local_node(&nodes, "laptop"), None);
        assert_eq!(local_node(&nodes, "twin"), None);
        let pod = |name: &str, phase: &str| -> Pod {
            serde_json::from_value(json!({"metadata": {"namespace": "lemonade", "name": name}, "status": {"phase": phase}}))
                .unwrap()
        };
        assert_eq!(
            running(&[
                pod("a", "Running"),
                pod("b", "Succeeded"),
                pod("c", "Pending"),
                pod("d", "Failed")
            ]),
            ["lemonade/a", "lemonade/c"]
        );
    }

    /// A client of the test cluster `L8S_KUBECONFIG` names.
    async fn test_cluster() -> Client {
        let path = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let config = kube::Config::from_custom_kubeconfig(
            kube::config::Kubeconfig::read_from(&path).unwrap(),
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        Client::try_from(config).unwrap()
    }

    /// A pod in `namespace` on Node `node`, labeled as the chart labels Lemonade's.
    async fn lemonade_pod(client: &Client, namespace: &str, node: &str) -> String {
        let pod: Pod = serde_json::from_value(json!({
            "metadata": {"name": format!("lemonade-{node}"), "labels": {"app.kubernetes.io/name": "l8s", "app.kubernetes.io/component": "lemonade"}},
            "spec": {"nodeName": node, "containers": [{"name": "pause", "image": "registry.k8s.io/pause:3.10"}]},
        }))
        .unwrap();
        Api::<Pod>::namespaced(client.clone(), namespace)
            .create(&kube::api::PostParams::default(), &pod)
            .await
            .unwrap();
        pod.metadata.name.unwrap()
    }

    /// The Nodes a kubelet registered, which label themselves, unlike those other tests make and
    /// delete, each with its own `k3s.io/hostname`, to put back at the end.
    async fn registered_nodes(client: &Client) -> Vec<(String, Value)> {
        Api::<Node>::all(client.clone())
            .list(&ListParams::default().labels("kubernetes.io/hostname"))
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|node| {
                let hostname = node
                    .metadata
                    .annotations
                    .as_ref()
                    .and_then(|a| a.get("k3s.io/hostname").cloned());
                (node.metadata.name.unwrap(), json!(hostname))
            })
            .collect()
    }

    /// Namespace `name`, made after deleting what an earlier run that stopped partway left: its
    /// Lemonade pods, which count on their Nodes, and their namespaces.
    async fn fresh_namespace(client: &Client, name: &str) -> String {
        use k8s_openapi::api::core::v1::Namespace;
        use kube::api::{DeleteParams, Patch, PatchParams};
        let namespaces = Api::<Namespace>::all(client.clone());
        let leftovers = Api::<Pod>::all(client.clone())
            .list(&ListParams::default().labels("app.kubernetes.io/name=l8s"))
            .await
            .unwrap();
        for pod in leftovers.items {
            let namespace = pod.metadata.namespace.clone().unwrap();
            if namespace.starts_with("l8s-gpu-test-") {
                gone(client, &namespace, &pod.metadata.name.unwrap()).await;
                let _ = namespaces
                    .delete(&namespace, &DeleteParams::default())
                    .await;
            }
        }
        let namespace =
            json!({"apiVersion": "v1", "kind": "Namespace", "metadata": {"name": name}});
        namespaces
            .patch(
                name,
                &PatchParams::apply("l8s-cli-test"),
                &Patch::Apply(namespace),
            )
            .await
            .unwrap();
        name.to_owned()
    }

    /// Deletes pod `name` in `namespace` at once, and waits until it's gone.
    async fn gone(client: &Client, namespace: &str, name: &str) {
        let pods = Api::<Pod>::namespaced(client.clone(), namespace);
        pods.delete(name, &kube::api::DeleteParams::default().grace_period(0))
            .await
            .unwrap();
        let deleted = kube::runtime::wait::await_condition(
            pods,
            name,
            kube::runtime::wait::conditions::is_deleted(""),
        );
        tokio::time::timeout(Duration::from_secs(60), deleted)
            .await
            .unwrap()
            .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn an_uninstall_that_keeps_k3s_resets_this_host_s_gpus_only_once_no_lemonade_runs_on_its_node()
     {
        use k8s_openapi::api::core::v1::Namespace;
        use kube::api::{DeleteParams, Patch, PatchParams};
        let client = test_cluster().await;
        let nodes = Api::<Node>::all(client.clone());
        let before = registered_nodes(&client).await;
        let names: Vec<String> = before.iter().map(|(name, _)| name.clone()).collect();
        let node = names.first().expect("the test cluster has no Node").clone();
        // K3s annotates its Node with its host's name; the first Node takes one made up here.
        let hostname = format!("l8s-gpu-test-{}", std::process::id());
        let annotate = |value: Value| {
            Patch::Merge(json!({"metadata": {"annotations": {"k3s.io/hostname": value}}}))
        };
        nodes
            .patch(&node, &PatchParams::default(), &annotate(json!(hostname)))
            .await
            .unwrap();
        let other = fresh_namespace(&client, &format!("{hostname}-other")).await;
        let root = std::env::temp_dir().join(&hostname);
        let here = Here {
            hostname: hostname.clone(),
            sysfs: sysfs(&root, &[("card1", "amdgpu", Some("1\n"), true)]),
            rule: GpuRule::Ours,
        };
        let shown = |steps: Result<Vec<Step>, String>| {
            steps.map(|steps| steps.iter().map(ToString::to_string).collect::<Vec<_>>())
        };
        // Another release's Lemonade still runs on this host's Node, so its GPUs stay isolated.
        let lemonade = lemonade_pod(&client, &other, &node).await;
        let kept = left_steps(&client, &here).await.unwrap_err();
        assert!(kept.contains(&format!("{other}/{lemonade}")), "{kept}");
        // On a cluster without this host, as --context to another reaches, l8s can't tell, and keeps them.
        let elsewhere = Here {
            hostname: "not-a-node".to_owned(),
            ..here.clone()
        };
        assert!(
            left_steps(&client, &elsewhere)
                .await
                .unwrap_err()
                .starts_with("l8s can't tell")
        );
        gone(&client, &other, &lemonade).await;
        assert_eq!(
            shown(left_steps(&client, &here).await),
            Ok(vec![
                format!(
                    "sudo tee {} < [0]",
                    here.sysfs
                        .join("class/drm/card1/device/enforce_isolation")
                        .display()
                ),
                format!("sudo rm -f {GPU_ISOLATION_RULE}"),
            ])
        );
        // With more Nodes, as CI's cluster has, a Lemonade on another one doesn't hold this host's GPUs,
        // and a second Node with this host's name leaves l8s unable to tell which is its own.
        if let Some(twin) = names.get(1) {
            let far = lemonade_pod(&client, &other, twin).await;
            assert!(left_steps(&client, &here).await.is_ok());
            nodes
                .patch(twin, &PatchParams::default(), &annotate(json!(hostname)))
                .await
                .unwrap();
            let unsure = left_steps(&client, &here).await.unwrap_err();
            assert!(unsure.starts_with("l8s can't tell"), "{unsure}");
            gone(&client, &other, &far).await;
        }
        // A rule an admin wrote stays.
        assert_eq!(
            shown(
                left_steps(
                    &client,
                    &Here {
                        rule: GpuRule::Foreign,
                        ..here
                    }
                )
                .await
            ),
            Ok(Vec::new())
        );
        Api::<Namespace>::all(client.clone())
            .delete(&other, &DeleteParams::default())
            .await
            .unwrap();
        for (name, value) in before {
            match nodes
                .patch(&name, &PatchParams::default(), &annotate(value))
                .await
            {
                Ok(_) => {}
                // Gone since the list, as another test's Node may be.
                Err(kube::Error::Api(status)) if status.code == 404 => {}
                Err(e) => panic!("{name}: {e}"),
            }
        }
        fs::remove_dir_all(&root).unwrap();
    }

    // Only Linux reads sysfs, and runs udev.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_boot_rule_sets_each_partition_of_a_gpu_to_1() {
        let dir = std::env::temp_dir().join(format!("l8s-udev-{}", std::process::id()));
        let device = dir.join("devices/pci0000:00/0000:c3:00.0");
        fs::create_dir_all(&device).unwrap();
        let (_, program) = GPU_ISOLATION_UDEV.split_once("PROGRAM==\"").unwrap();
        let (program, _) = program.split_once('"').unwrap();
        let program = program.replace("/sys%p", &device.display().to_string());
        let argv: Vec<&str> = program.split(' ').collect();
        for (now, then) in [("0\n", "1\n"), ("0 2 3 1\n", "1 1 1 1\n")] {
            fs::write(device.join("enforce_isolation"), now).unwrap();
            let output = Command::new(argv[0]).args(&argv[1..]).output().unwrap();
            assert_eq!(String::from_utf8(output.stdout).unwrap(), then);
        }
        let rule = dir.join("90-l8s-gpu-isolation.rules");
        fs::write(&rule, GPU_ISOLATION_UDEV).unwrap();
        let verified = Command::new("udevadm").arg("verify").arg(&rule).output();
        fs::remove_dir_all(&dir).unwrap();
        if let Ok(verified) = verified {
            assert!(
                verified.status.success(),
                "{}",
                String::from_utf8_lossy(&verified.stdout)
            );
        }
    }

    #[test]
    fn a_hang_needs_systemd_and_a_reboot_doesn_t() {
        assert!(
            check_panic(Panic::Hang, false)
                .unwrap_err()
                .contains("doesn't run systemd")
        );
        assert_eq!(check_panic(Panic::Hang, true), Ok(()));
        assert_eq!(check_panic(Panic::Reboot, false), Ok(()));
    }

    #[test]
    fn a_hang_writes_and_enables_the_unit_for_its_service_and_a_reboot_removes_it() {
        let written = |steps: &[Step]| -> Vec<(String, Vec<u8>)> {
            steps
                .iter()
                .filter_map(|step| match step {
                    Step::Run(Run {
                        argv,
                        stdin: Some(Input::Bytes { bytes, .. }),
                        ..
                    }) => Some((argv.last()?.clone(), bytes.clone())),
                    _ => None,
                })
                .collect()
        };
        let commands = |steps: &[Step]| -> Vec<String> {
            steps
                .iter()
                .filter_map(|step| match step {
                    Step::Run(run) if run.stdin.is_none() => Some(run.argv.join(" ")),
                    _ => None,
                })
                .collect()
        };
        for service in ["k3s", "k3s-agent"] {
            let hang = Panic::Hang.steps(service, false);
            assert_eq!(
                written(&hang),
                [(
                    NO_PANIC_REBOOT_UNIT.to_owned(),
                    no_panic_reboot_unit(service).into_bytes()
                )]
            );
            assert_eq!(
                commands(&hang),
                [
                    format!("rm -f {KUBELET_SYSCTLS_FILE}"),
                    format!("systemctl enable {NO_PANIC_REBOOT}")
                ]
            );
            assert_eq!(Panic::Hang.steps(service, true), hang);
        }
        let reboot = Panic::Reboot.steps("k3s", true);
        assert_eq!(
            commands(&reboot),
            [
                format!("systemctl disable --now {NO_PANIC_REBOOT}"),
                format!("rm -f {NO_PANIC_REBOOT_UNIT}"),
                format!("sysctl -p {KUBELET_SYSCTLS_FILE}")
            ]
        );
        assert_eq!(
            written(&reboot),
            [(
                KUBELET_SYSCTLS_FILE.to_owned(),
                KUBELET_SYSCTLS.as_bytes().to_vec()
            )]
        );
        assert_eq!(
            commands(&Panic::Reboot.steps("k3s", false)),
            [format!("sysctl -p {KUBELET_SYSCTLS_FILE}")]
        );
        assert!(
            Panic::Reboot
                .kubelet_flags()
                .starts_with("--protect-kernel-defaults --kubelet-arg=")
        );
        assert!(
            !Panic::Hang
                .kubelet_flags()
                .contains("protect-kernel-defaults")
        );
    }

    fn proxy() -> Proxy {
        Proxy {
            https: "http://alice:s3cret@proxy.example.lan:3128".to_owned(),
            http: None,
            no: vec!["corp.example".to_owned(), "localhost".to_owned()],
            addresses: vec!["10.1.2.3".parse().unwrap()],
        }
    }

    #[cfg(unix)]
    #[test]
    fn behind_a_proxy_k3s_gets_it_from_a_file_only_root_reads_and_the_plan_hides_its_password() {
        let host = Host {
            proxy: Some(proxy()),
            ..linux()
        };
        let options = Options {
            cpu: true,
            ..Options::default()
        };
        let planned = plan(&host, &options, &linux_settings(local_chart()), None)
            .unwrap()
            .0;
        golden("install-linux-proxy", &planned);
        assert!(!planned.to_string().contains("s3cret"), "{planned}");
        let written = planned
            .0
            .iter()
            .find_map(|step| match step {
                Step::Run(Run {
                    argv,
                    stdin: Some(Input::Bytes { bytes, .. }),
                    ..
                }) if argv.last().map(String::as_str) == Some(K3S_PROXY_ENV) => {
                    Some((argv.clone(), String::from_utf8(bytes.clone()).unwrap()))
                }
                _ => None,
            })
            .unwrap();
        assert_eq!(written.0[..4], ["install", "-D", "-m", "0600"]);
        // The registry's host too, where hosts and the server's containerd pull from zot, past the proxy.
        assert_eq!(
            written.1,
            "HTTPS_PROXY='http://alice:s3cret@proxy.example.lan:3128'\nNO_PROXY='localhost,127.0.0.0/8,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,198.18.0.0/15,.svc,.cluster.local,192.0.2.10,corp.example'\n"
        );
    }

    /// What the plan's K3s installer command, with the `.curlrc` the plan writes, prints when its
    /// script downloads K3s as install.sh does, with `curl -o $1 -sfL $2` to a file, which curl can
    /// start again where it couldn't standard output, from a server on localhost that `serve` runs.
    #[cfg(target_os = "linux")]
    fn installer_download(
        serve: impl FnOnce(TcpListener) + Send + 'static,
    ) -> std::process::Output {
        use std::io::Write as _;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || serve(listener));
        let dir = std::env::temp_dir().join(format!("l8s-curl-home-{}-{port}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let steps = k3s_steps(
            &linux_settings(local_chart()),
            K3S_VERSION,
            [],
            &[],
            None,
            None,
        );
        let runs: Vec<&Run> = steps
            .iter()
            .filter_map(|step| match step {
                Step::Run(run) => Some(run),
                _ => None,
            })
            .collect();
        let curlrc = format!("{K3S_CURL_HOME}/.curlrc");
        if let Some(Input::Bytes { bytes, .. }) = runs
            .iter()
            .find(|run| run.root && run.argv.last() == Some(&curlrc))
            .and_then(|run| run.stdin.as_ref())
        {
            fs::write(dir.join(".curlrc"), bytes).unwrap();
        }
        let installer = runs.iter().find(|run| run.stdin_sha256.is_some()).unwrap();
        let argv: Vec<String> = installer
            .argv
            .iter()
            .map(|arg| arg.replace(K3S_CURL_HOME, dir.to_str().unwrap()))
            .collect();
        let mut script = Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        script
            .stdin
            .take()
            .unwrap()
            .write_all(
                format!(
                    "curl -o {0} -sfL http://127.0.0.1:{port}/k3s && cat {0}",
                    dir.join("k3s").display()
                )
                .as_bytes(),
            )
            .unwrap();
        let output = script.wait_with_output().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        server.join().unwrap();
        output
    }

    /// Reads a request on `stream`, through its headers.
    #[cfg(target_os = "linux")]
    fn requested(stream: std::net::TcpStream) -> std::io::BufReader<std::net::TcpStream> {
        use std::io::BufRead as _;
        let mut reader = std::io::BufReader::new(stream);
        let mut line = String::new();
        while reader.read_line(&mut line).unwrap() > 2 {
            line.clear();
        }
        reader
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn k3s_s_installer_s_downloads_retry_an_answer_that_failed() {
        use std::io::Write as _;
        // As GitHub did for 14 minutes on 2026-12-16: a 504, then the file.
        let output = installer_download(|listener| {
            for (status, body) in [("504 Gateway Timeout", ""), ("200 OK", "k3s")] {
                let mut reader = requested(listener.accept().unwrap().0);
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"k3s");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_device_plugin_s_chart_download_retries_an_answer_that_failed() {
        use std::io::Write as _;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for (status, body) in [("504 Gateway Timeout", ""), ("200 OK", "chart")] {
                let mut reader = requested(listener.accept().unwrap().0);
                write!(
                    reader.get_mut(),
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let dir = std::env::temp_dir().join(format!("l8s-plugin-fetch-{}", std::process::id()));
        let installed = linux_settings(local_chart());
        let Some(Step::Kube(Kube::DevicePlugin(plugin))) =
            device_plugin_steps(&installed, true).into_iter().next()
        else {
            panic!("no device plugin step")
        };
        // The plan's own download, to here, from the server above.
        let archive = dir.join("amd-gpu.tgz");
        let argv: Vec<String> = plugin
            .fetch
            .argv
            .iter()
            .map(|arg| match arg {
                url if url.starts_with("https://") => {
                    format!("http://127.0.0.1:{port}/amd-gpu.tgz")
                }
                path if *path == plugin.archive.display().to_string() => {
                    archive.display().to_string()
                }
                other => other.clone(),
            })
            .collect();
        let fetched = Command::new(&argv[0]).args(&argv[1..]).output().unwrap();
        let got = fs::read_to_string(&archive);
        let _ = fs::remove_dir_all(&dir);
        assert!(fetched.status.success(), "{fetched:?}");
        assert_eq!(got.unwrap(), "chart");
        server.join().unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "waits out the 20 s a stalled download has"]
    fn k3s_s_installer_s_downloads_retry_one_that_stalled() {
        use std::io::Write as _;
        // As GitHub's release CDN did for 5 minutes on 2026-12-18: part of the file, then nothing.
        let output = installer_download(|listener| {
            let mut stalled = requested(listener.accept().unwrap().0);
            write!(
                stalled.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\nk3s"
            )
            .unwrap();
            let mut whole = requested(listener.accept().unwrap().0);
            write!(
                whole.get_mut(),
                "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nConnection: close\r\n\r\nk3s"
            )
            .unwrap();
            drop(stalled);
        });
        assert!(output.status.success(), "{output:?}");
        assert_eq!(output.stdout, b"k3s");
    }

    #[cfg(unix)]
    #[test]
    fn k3s_s_installer_runs_with_the_proxy_its_file_holds() {
        let dir = std::env::temp_dir().join(format!("l8s-proxy-env-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("l8s-proxy.env");
        let steps = k3s_steps(
            &linux_settings(local_chart()),
            K3S_VERSION,
            [],
            &[],
            None,
            Some((&proxy(), &["server.example.lan"])),
        );
        let mut runs = steps.iter().filter_map(|step| match step {
            Step::Run(run) => Some(run),
            _ => None,
        });
        let Some(Input::Bytes { bytes, .. }) = &runs
            .find(|run| run.argv.last().map(String::as_str) == Some(K3S_PROXY_ENV))
            .unwrap()
            .stdin
        else {
            panic!("no proxy file")
        };
        fs::write(&file, bytes).unwrap();
        let installer = runs.find(|run| run.stdin_sha256.is_some()).unwrap();
        let argv: Vec<String> = installer
            .argv
            .iter()
            .map(|arg| arg.replace(K3S_PROXY_ENV, file.to_str().unwrap()))
            .collect();
        let mut script = Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(
            &mut script.stdin.take().unwrap(),
            br#"echo "$INSTALL_K3S_VERSION $HTTPS_PROXY $NO_PROXY""#,
        )
        .unwrap();
        let output = script.wait_with_output().unwrap();
        fs::remove_dir_all(&dir).unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "{K3S_VERSION} {} {}\n",
                proxy().https,
                proxy().no_proxy(&["server.example.lan"])
            )
        );
    }

    #[test]
    fn the_proxy_comes_from_either_case_of_each_variable_with_its_address() {
        let env = |vars: &[(&str, &str)]| {
            let vars: Vec<(String, String)> = vars
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect();
            move |name: &str| {
                vars.iter()
                    .find(|(given, _)| given == name)
                    .map(|(_, value)| value.clone())
            }
        };
        assert_eq!(Proxy::from_vars(env(&[("NO_PROXY", "a")])), None);
        assert_eq!(Proxy::from_vars(env(&[("HTTPS_PROXY", "")])), None);
        assert_eq!(
            Proxy::from_vars(env(&[
                ("https_proxy", "http://bob:pw@10.1.2.3:3128/"),
                ("no_proxy", " corp.example, ,.lan ")
            ])),
            Some(Proxy {
                https: "http://bob:pw@10.1.2.3:3128/".to_owned(),
                http: None,
                no: vec!["corp.example".to_owned(), ".lan".to_owned()],
                addresses: vec!["10.1.2.3".parse().unwrap()],
            })
        );
        let upper = Proxy::from_vars(env(&[
            ("HTTPS_PROXY", "http://[fd00::3]:3128"),
            ("https_proxy", "http://ignored:1"),
            ("HTTP_PROXY", "http://[fd00::3]:3128"),
        ]))
        .unwrap();
        assert_eq!(upper.https, "http://[fd00::3]:3128");
        assert_eq!(upper.http.as_deref(), Some("http://[fd00::3]:3128"));
        assert_eq!(upper.addresses, ["fd00::3".parse::<IpAddr>().unwrap()]);
    }

    #[test]
    fn a_proxy_without_a_scheme_is_http_and_its_password_still_goes_to_a_secret() {
        let given = Proxy::from_vars(|name| {
            (name == "HTTPS_PROXY" || name == "HTTP_PROXY")
                .then(|| "alice:s3cret@10.1.2.3:3128".to_owned())
        })
        .unwrap();
        assert_eq!(given.https, "http://alice:s3cret@10.1.2.3:3128");
        assert_eq!(
            given.http.as_deref(),
            Some("http://alice:s3cret@10.1.2.3:3128")
        );
        assert_eq!(given.addresses, ["10.1.2.3".parse::<IpAddr>().unwrap()]);
        let Step::Private { text, .. } = given.chart_values(PathBuf::from("v.json")) else {
            unreachable!()
        };
        let values: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(values["proxy"]["https"], "http://10.1.2.3:3128");
        assert_eq!(values["proxy"]["existingSecret"], PROXY_SECRET);
        assert!(given.secret("lemonade").is_some());
        let shown = format!("{}", given.k3s_env(&[]));
        assert!(!shown.contains("s3cret"), "{shown}");
        assert!(shown.contains("http://***@10.1.2.3:3128"), "{shown}");
    }

    #[test]
    fn a_proxy_s_password_goes_to_a_secret_and_never_into_helm_s_values() {
        let values = |proxy: &Proxy| {
            let Step::Private { text, shown, .. } = proxy.chart_values(PathBuf::from("v.json"))
            else {
                unreachable!()
            };
            assert_eq!(text, shown);
            serde_json::from_str::<Value>(&text).unwrap()["proxy"].clone()
        };
        let with = proxy();
        let given = values(&with);
        assert_eq!(given["https"], "http://proxy.example.lan:3128");
        assert_eq!(given["existingSecret"], PROXY_SECRET);
        assert!(!given.to_string().contains("s3cret"), "{given}");
        let Some(Step::Kube(Kube::ProxySecret {
            namespace,
            name,
            url: Input::Bytes { bytes, .. },
        })) = with.secret("ai")
        else {
            panic!("no Secret for a proxy with a password")
        };
        assert_eq!((namespace.as_str(), name.as_str()), ("ai", PROXY_SECRET));
        assert_eq!(bytes, with.https.as_bytes());
        let without = Proxy {
            https: "http://proxy.example.lan:3128".to_owned(),
            ..proxy()
        };
        assert_eq!(values(&without)["https"], "http://proxy.example.lan:3128");
        assert_eq!(values(&without)["existingSecret"], "");
        assert!(without.secret("ai").is_none());
        let token = Proxy {
            https: "http://TOKEN@proxy.example.lan:3128".to_owned(),
            ..proxy()
        };
        assert_eq!(values(&token)["https"], "http://proxy.example.lan:3128");
        assert_eq!(values(&token)["existingSecret"], PROXY_SECRET);
        assert!(token.secret("ai").is_some());
        assert!(!format!("{}", token.k3s_env(&[])).contains("TOKEN"));
        for (url, bare) in [
            (
                "http://alice:s3cret@proxy:3128/",
                Some("http://proxy:3128/"),
            ),
            ("http://TOKEN@proxy:3128", Some("http://proxy:3128")),
            ("http://proxy:3128", None),
            ("proxy:3128", None),
        ] {
            assert_eq!(without_credentials(url).as_deref(), bare, "{url}");
        }
    }

    #[test]
    fn a_proxy_url_s_password_never_reaches_a_plan() {
        for (url, shown) in [
            (
                "http://alice:s3cret@proxy.example.lan:3128",
                "http://***@proxy.example.lan:3128",
            ),
            ("http://alice:p@ss@proxy:3128/", "http://***@proxy:3128/"),
            ("http://TOKEN@proxy:3128", "http://***@proxy:3128"),
            (
                "http://proxy.example.lan:3128",
                "http://proxy.example.lan:3128",
            ),
            ("proxy:3128", "proxy:3128"),
        ] {
            assert_eq!(redacted(url), shown);
        }
        let quoted = Proxy {
            https: "http://bob:it's@proxy:3128".to_owned(),
            ..proxy()
        }
        .k3s_env(&[]);
        let Step::Run(Run {
            stdin: Some(Input::Bytes { bytes, .. }),
            ..
        }) = quoted
        else {
            unreachable!()
        };
        assert!(
            String::from_utf8(bytes)
                .unwrap()
                .starts_with(r"HTTPS_PROXY='http://bob:it'\''s@proxy:3128'")
        );
    }

    #[test]
    fn the_audit_log_never_takes_a_body() {
        let policy: Value = serde_saphyr::from_str(AUDIT_POLICY).unwrap();
        let rules = policy["rules"].as_array().unwrap();
        assert_eq!(rules.last().unwrap()["level"], "Metadata");
        for rule in rules {
            assert!(
                ["None", "Metadata"].contains(&rule["level"].as_str().unwrap()),
                "{rule}"
            );
        }
    }

    #[test]
    fn the_audit_log_keeps_14_days_by_default_or_the_days_given_and_reruns_keep_them() {
        let flags = |days| k3s_server_flags(Panic::Reboot, days);
        for line in K3S_SERVER_ARGS.lines() {
            assert!(flags(AUDIT_DAYS).contains(&line.to_owned()), "{line}");
        }
        assert!(flags(AUDIT_DAYS).contains(&"--kube-apiserver-arg=audit-log-maxage=14".to_owned()));
        assert!(
            flags(AUDIT_DAYS).contains(&"--kube-apiserver-arg=audit-log-maxbackup=22".to_owned())
        );
        let thirty = flags(30);
        assert!(thirty.contains(&"--kube-apiserver-arg=audit-log-maxage=30".to_owned()));
        assert!(thirty.contains(&"--kube-apiserver-arg=audit-log-maxbackup=46".to_owned()));
        let given = Options {
            audit_days: Some(30),
            ..Options::default()
        };
        let (thirty_days, installed) =
            plan(&linux(), &given, &linux_settings(local_chart()), None).unwrap();
        // A Linux host's plan joins Linux paths, as the other Linux plans' goldens are read on Unix.
        if cfg!(unix) {
            golden("install-linux-audit-days", &thirty_days);
        }
        assert_eq!(installed.file.audit_days, Some(30));
        let rerun = Settings {
            file: File {
                audit_days: Some(30),
                ..File::default()
            },
            ..linux_settings(local_chart())
        };
        let (kept, _) = plan(&linux(), &Options::default(), &rerun, None).unwrap();
        assert!(kept.to_string().contains("audit-log-maxage=30 "), "{kept}");
        let elsewhere = Options {
            audit_days: Some(30),
            no_k3s: true,
            ..Options::default()
        };
        let refused = plan(&linux(), &elsewhere, &linux_settings(local_chart()), None).unwrap_err();
        assert!(
            refused.starts_with("--audit-days sets the audit log"),
            "{refused}"
        );
        let upgrading = upgrade(&given, &linux_settings(released()), None).unwrap_err();
        assert!(
            upgrading.contains("l8s install --audit-days without --values"),
            "{upgrading}"
        );
    }

    #[test]
    fn the_audit_log_leaves_out_only_the_release_s_gateway_s_watches_of_what_it_may_read() {
        assert!(AUDIT_POLICY.contains(AUDIT_GATEWAY));
        assert!(AUDIT_POLICY.contains(AUDIT_NAMESPACES));
        let settings = Settings {
            namespace: "ai".to_owned(),
            release: "team".to_owned(),
            ..linux_settings(released())
        };
        let policy: Value = serde_saphyr::from_str(&audit_policy(&settings)).unwrap();
        let gateway = policy["rules"]
            .as_array()
            .unwrap()
            .iter()
            .find(|rule| rule.get("users").is_some())
            .unwrap();
        assert_eq!(
            gateway,
            &json!({
                "level": "None",
                "users": ["system:serviceaccount:ai:team-gateway"],
                "verbs": ["list", "watch"],
                "namespaces": ["ai", ""],
                "resources": [
                    {"group": "l8s.lemonade-server.ai", "resources": ["users", "sessions", "models", "modeldeployments", "tools"]},
                    {"group": "discovery.k8s.io", "resources": ["endpointslices"]},
                    {"group": "", "resources": ["nodes"]},
                ],
            })
        );
    }

    #[test]
    fn pod_security_restricts_every_namespace_but_kube_system() {
        let admission: Value = serde_saphyr::from_str(ADMISSION).unwrap();
        let config = &admission["plugins"][0]["configuration"];
        assert_eq!(admission["plugins"][0]["name"], "PodSecurity");
        assert_eq!(
            config["defaults"],
            json!({
                "enforce": "restricted",
                "enforce-version": "latest",
                "audit": "restricted",
                "audit-version": "latest",
                "warn": "restricted",
                "warn-version": "latest",
            })
        );
        assert_eq!(config["exemptions"], json!({"namespaces": ["kube-system"]}));
    }

    #[test]
    fn the_api_server_reads_the_files_the_install_writes_before_k3s_starts() {
        let steps = plan(
            &linux(),
            &Options::default(),
            &linux_settings(local_chart()),
            None,
        )
        .unwrap()
        .0
        .0;
        let k3s = steps
            .iter()
            .position(|step| matches!(step, Step::Run(run) if run.stdin_sha256.is_some()))
            .unwrap();
        let Step::Run(install) = &steps[k3s] else {
            unreachable!()
        };
        let flags = install.argv.join(" ");
        let written: Vec<(&str, Vec<u8>)> = steps[..k3s]
            .iter()
            .filter_map(|step| match step {
                Step::Run(Run {
                    argv,
                    stdin: Some(Input::Bytes { bytes, .. }),
                    ..
                }) => Some((argv.last()?.as_str(), bytes.clone())),
                _ => None,
            })
            .collect();
        for (path, text, flag) in [
            (K3S_AUDIT_POLICY, AUDIT_POLICY, "audit-policy-file"),
            (K3S_ADMISSION, ADMISSION, "admission-control-config-file"),
        ] {
            assert!(
                written.contains(&(path, text.as_bytes().to_vec())),
                "{path}"
            );
            assert!(flags.contains(&format!("{flag}={path} ")), "{flags}");
        }
        assert!(
            written
                .iter()
                .any(|(path, _)| *path == KUBELET_SYSCTLS_FILE)
        );
        let admission: Value = serde_saphyr::from_str(ADMISSION).unwrap();
        let plugins: Vec<&str> = admission["plugins"]
            .as_array()
            .unwrap()
            .iter()
            .map(|plugin| plugin["name"].as_str().unwrap())
            .collect();
        assert_eq!(plugins, ["PodSecurity", "EventRateLimit"]);
        assert!(flags.contains("enable-admission-plugins=NodeRestriction,EventRateLimit,"));
    }

    #[test]
    fn the_playbook_s_k3s_server_is_hardened_as_the_install_s() {
        let playbook = include_str!("../../../docs/playbooks/several-hosts.md")
            .replace('\r', "")
            .replace("\n   ", "\n");
        for text in [AUDIT_POLICY, ADMISSION, &no_panic_reboot_unit("k3s")] {
            assert!(playbook.contains(text), "{text}");
        }
        assert!(playbook.contains(&format!(
            "printf '%s\\n' {} |",
            KUBELET_SYSCTLS.trim_end().replace('\n', " ")
        )));
        let installed = plan(
            &linux(),
            &Options::default(),
            &linux_settings(local_chart()),
            None,
        )
        .unwrap()
        .0
        .to_string();
        let (_, exec) = installed.split_once("'INSTALL_K3S_EXEC=").unwrap();
        let (exec, _) = exec.split_once('\'').unwrap();
        let mut installed: Vec<String> = exec.split(' ').map(str::to_owned).collect();
        let (_, config) = playbook
            .split_once("sudo tee /etc/rancher/k3s/config.yaml >/dev/null <<EOF\n")
            .unwrap();
        let (config, _) = config.split_once("\nEOF\n").unwrap();
        let config: serde_json::Map<String, Value> = serde_saphyr::from_str(config).unwrap();
        let mut written: Vec<String> = config
            .into_iter()
            .filter(|(key, _)| !["node-name", "tls-san"].contains(&key.as_str()))
            .flat_map(|(key, value)| {
                let values = match value {
                    Value::Array(values) => values,
                    value => vec![value],
                };
                values.into_iter().map(move |value| match value {
                    Value::Bool(true) => format!("--{key}"),
                    Value::String(value) => format!("--{key}={value}"),
                    value => format!("--{key}={value}"),
                })
            })
            .collect();
        installed.sort();
        written.sort();
        assert_eq!(written, installed);
    }

    #[test]
    fn the_docs_and_lemonade_s_check_give_the_gpu_isolation_rule_install_writes_at_an_admin_s_path()
    {
        // l8s removes its own file only, so an admin writes the same rule to another.
        let line = GPU_ISOLATION_UDEV.lines().nth(1).unwrap();
        let rule = format!("`{line}` to `/etc/udev/rules.d/90-gpu-isolation.rules`");
        for doc in [
            include_str!("../../../docs/playbooks/several-hosts.md"),
            include_str!("../../../docs/playbooks/upgrade.md"),
        ] {
            assert!(doc.contains(&rule), "{rule}");
        }
        let check = format!(
            "echo '{}' | sudo tee /etc/udev/rules.d/90-gpu-isolation.rules",
            line.replace('"', "\\\"")
        );
        assert!(
            include_str!("../../../deploy/chart/lemonnetes/templates/deployment.yaml")
                .contains(&check),
            "{check}"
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

    #[test]
    #[cfg(unix)]
    fn a_rerun_keeps_the_registry_port_the_server_s_registries_yaml_names() {
        // A server set up when the chart's default port was 30500, which joined hosts pull from.
        let rerun = |registries: Option<String>| {
            plan(
                &Host {
                    k3s: K3sHere::Server,
                    registries: Existing {
                        text: registries,
                        ..Existing::default()
                    },
                    ..linux()
                },
                &Options {
                    audit_days: Some(7),
                    ..Options::default()
                },
                &linux_settings(local_chart()),
                None,
            )
            .unwrap()
            .0
            .to_string()
        };
        let older = rerun(Some(registries_yaml("192.0.2.10:30500")));
        assert!(older.contains("then from 192.0.2.10:30500 "), "{older}");
        assert!(!older.contains(":30050"), "{older}");
        // A server with none takes the chart's default.
        assert!(rerun(None).contains("then from 192.0.2.10:30050 "));
    }

    #[test]
    #[cfg(unix)]
    fn a_rerun_on_k3s_stops_at_a_pending_release_before_k3s_s_installer_restarts_it() {
        let (Plan(steps), _) = plan(
            &Host {
                k3s: K3sHere::Server,
                ..linux()
            },
            &Options::default(),
            &linux_settings(local_chart()),
            None,
        )
        .unwrap();
        let release = steps
            .iter()
            .position(|step| matches!(step, Step::Release(_)));
        // The first step that changes the host: anything run as root but the read of K3s's kubeconfig.
        let change = steps.iter().position(|step| {
            matches!(step, Step::Run(run) if run.root && run.argv != ["cat", K3S_KUBECONFIG])
        });
        assert!(
            release.is_some() && release < change,
            "{}",
            Plan(steps.clone())
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_k3s_server_already_here_is_read_before_anything_changes() {
        let plan_on = |k3s| {
            plan(
                &Host { k3s, ..linux() },
                &Options::default(),
                &linux_settings(local_chart()),
                None,
            )
        };
        let (here_plan, _) = plan_on(K3sHere::Server).unwrap();
        golden("install-linux-k3s-here", &here_plan);
        let Plan(steps) = here_plan;
        let here = PathBuf::from("/home/alice/.cache/l8s/k3s-here.yaml");
        let mut copy = Run::root(["cat", K3S_KUBECONFIG]);
        copy.stdout = Some(here.clone());
        assert_eq!(steps[0], Step::Run(copy));
        // Helm's hold on the release, through the K3s here's own kubeconfig, before anything changes.
        assert_eq!(steps[1], Step::Release(Some(here.clone())));
        assert_eq!(
            steps[2],
            Step::K3sHere {
                kubeconfig: here,
                flags: k3s_server_flags(Panic::Reboot, AUDIT_DAYS),
            }
        );
        let (Plan(fresh), _) = plan_on(K3sHere::None).unwrap();
        assert!(
            !fresh
                .iter()
                .any(|step| matches!(step, Step::K3sHere { .. }))
        );
        let agent = plan_on(K3sHere::NoServer).unwrap_err();
        assert!(agent.contains("l8s install --no-k3s"), "{agent}");
        // config.json records whether l8s created K3s, and a rerun on its own K3s keeps that.
        let recorded = |steps: &[Step]| {
            steps.iter().find_map(|step| match step {
                Step::Write { file, .. } => Some(file.k3s),
                _ => None,
            })
        };
        assert_eq!(recorded(&fresh), Some(Some(K3sOrigin::Created)));
        assert_eq!(recorded(&steps), Some(Some(K3sOrigin::Adopted)));
        for origin in [K3sOrigin::Created, K3sOrigin::Adopted] {
            let mut settings = linux_settings(local_chart());
            settings.file.k3s = Some(origin);
            let (Plan(rerun), _) = plan(
                &Host {
                    k3s: K3sHere::Server,
                    ..linux()
                },
                &Options::default(),
                &settings,
                None,
            )
            .unwrap();
            assert_eq!(recorded(&rerun), Some(Some(origin)));
        }
    }

    #[test]
    fn a_k3s_server_here_is_refused_unless_on_l8s_s_networks_and_at_most_one_minor_back() {
        let server = |pods: &str, services: &str, version: &str, args: &[&str]| K3sServer {
            nodes: vec![serde_json::from_value(json!({"spec": {"podCIDRs": [pods]}})).unwrap()],
            services: serde_json::from_value(
                json!({"metadata": {"name": "kubernetes"}, "spec": {"cidrs": [services]}}),
            )
            .unwrap(),
            version: version.to_owned(),
            traefik: !args.contains(&"--disable=traefik"),
            args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        };
        let flags = k3s_server_flags(Panic::Reboot, AUDIT_DAYS);
        let foreign = server(
            "10.42.0.0/24",
            "10.43.0.0/16",
            "v1.36.4+k3s1",
            &["--tls-san=k3s.example.lan"],
        )
        .check(&flags)
        .unwrap_err();
        assert_eq!(
            foreign,
            "K3s v1.36.4+k3s1 already runs here, and l8s install would move its pods from 10.42.0.0/24 and its Services from 10.43.0.0/16 to 198.18.0.0/16 and 198.19.0.0/17, which K3s can't do to a running cluster; take it from v1.36.4+k3s1 to v1.37.2+k3s1; remove Traefik; drop its flags --tls-san=k3s.example.lan. To install Lemonnetes on it as it is, run l8s install --no-k3s; to let l8s install set K3s up, remove it and all it runs with sudo k3s-uninstall.sh, and run l8s install again"
        );
        let mut unassigned = server(
            "10.42.0.0/24",
            "10.43.0.0/16",
            "v1.37.2+k3s1",
            &["--disable=traefik"],
        );
        unassigned.nodes = vec![serde_json::from_value(json!({"spec": {}})).unwrap()];
        let refused = unassigned.check(&flags).unwrap_err();
        assert!(
            refused.contains("would move its pods, which have no network yet, and its Services from 10.43.0.0/16 to 198.18.0.0/16 and 198.19.0.0/17, which"),
            "{refused}"
        );
        let ours = [
            "--disable=traefik",
            "--cluster-cidr=198.18.0.0/16",
            "--service-cidr=198.19.0.0/17",
        ];
        for version in ["v1.37.2+k3s1", "v1.36.4+k3s1", "v1.37.1+k3s2"] {
            server("198.18.0.0/24", "198.19.0.0/17", version, &ours)
                .check(&flags)
                .unwrap();
        }
        for (version, refused) in [
            (
                "v1.37.2+k3s2",
                "take it back from v1.37.2+k3s2 to v1.37.2+k3s1",
            ),
            ("v1.38.0+k3s1", "take it back from v1.38.0+k3s1"),
            ("v1.35.5+k3s1", "more than one minor version at once"),
        ] {
            let error = server("198.18.0.0/24", "198.19.0.0/17", version, &ours)
                .check(&flags)
                .unwrap_err();
            assert!(error.contains(refused), "{error}");
            assert!(error.contains("l8s install --no-k3s"), "{error}");
        }
    }

    #[test]
    fn k3s_s_service_arguments_come_from_systemctl_show() {
        let shown = "{ path=/usr/local/bin/k3s ; argv[]=/usr/local/bin/k3s server --tls-san=k3s.example.lan --disable=traefik ; ignore_errors=no ; start_time=[n/a] ; stop_time=[n/a] ; pid=0 ; code=(null) ; status=0/0 }\n";
        assert_eq!(
            service_args(shown),
            ["--tls-san=k3s.example.lan", "--disable=traefik"]
        );
        assert_eq!(service_args(""), Vec::<String>::new());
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

    #[test]
    fn a_cpu_install_gives_engines_two_slots_which_values_files_can_change() {
        let options = Options {
            cpu: true,
            values: vec![PathBuf::from("/home/alice/tools.yaml")],
            ..Options::default()
        };
        let settings = linux_settings(released());
        let steps = plan(&linux(), &options, &settings, None).unwrap().0.0;
        let cpu = settings
            .dirs
            .cache
            .join("cpu-values.lemonade.lemonade.json");
        assert!(
            steps
                .iter()
                .any(|step| matches!(step, Step::CpuSlots(path) if *path == cpu))
        );
        let install = steps
            .iter()
            .find_map(|step| match step {
                Step::Helm(run)
                    if run.argv.contains(&"--install".to_owned())
                        && run.argv.contains(&"lemonade".to_owned()) =>
                {
                    Some(run.argv.join(" "))
                }
                _ => None,
            })
            .unwrap();
        let ours = install.find(&format!("-f {}", cpu.display())).unwrap();
        assert!(
            ours < install.find("-f /home/alice/tools.yaml").unwrap(),
            "{install}"
        );
        let gpu = plan(&linux(), &Options::default(), &settings, None)
            .unwrap()
            .0
            .0;
        assert!(
            !gpu.iter()
                .any(|step| matches!(step, Step::CpuSlots(path) if *path == cpu))
        );
        // Another release's install, which may run at once, writes a file of its own.
        let other = Settings {
            release: "other".to_owned(),
            ..settings.clone()
        };
        let theirs = plan(&linux(), &options, &other, None).unwrap().0.0;
        let theirs = theirs.iter().find_map(|step| match step {
            Step::CpuSlots(path) => Some(path),
            _ => None,
        });
        assert!(theirs.is_some_and(|path| *path != cpu), "{theirs:?}");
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

    /// `--no-k3s` pins the context of the kubeconfig it used, which may sit where l8s keeps the
    /// one it copies from K3s, as on kind in the Quickstart's check.
    #[cfg(unix)]
    #[test]
    fn values_files_upgrade_a_no_k3s_install_whose_kubeconfig_sits_where_l8s_keeps_k3s_s() {
        let cluster = UnreachableCluster::new();
        let dir = std::env::temp_dir().join(format!("l8s-no-k3s-here-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        fs::copy(&cluster.0, &kubeconfig).unwrap();
        let file = File {
            kubeconfig: Some(kubeconfig),
            context: Some("l8s-test".to_owned()),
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
            values: vec![PathBuf::from("engines.yaml")],
            ..Options::default()
        };
        let upgrading = {
            let _fork = FORK.lock().unwrap();
            upgrades(&options, &installed, &dir.join("server"))
        };
        fs::remove_dir_all(&dir).unwrap();
        let refused = upgrading.unwrap_err();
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
        let hang = Options {
            values: options.values.clone(),
            panic: Panic::Hang,
            ..Options::default()
        };
        assert_eq!(
            upgrade(&hang, &linux_settings(released()), None).unwrap_err(),
            "release lemonade exists, so l8s install --values only upgrades it with those files and leaves K3s as it is; run l8s install --no-panic-reboot without --values to keep the host from rebooting on a kernel panic"
        );
        let several = Options {
            several_hosts: SeveralHosts::Yes,
            panic: Panic::Hang,
            ..Options::default()
        };
        assert_eq!(
            upgrade(&several, &linux_settings(released()), None).unwrap_err(),
            "release lemonade exists, so l8s install --several-hosts only switches it to several hosts and leaves K3s as it is; run l8s install --no-panic-reboot without --several-hosts to keep the host from rebooting on a kernel panic"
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

    #[test]
    fn a_grow_with_values_that_drop_models_or_engines_says_so_and_needs_allow_removal() {
        let current = json!({
            "models": ["Qwen3-0.6B-GGUF", {"name": "Whisper-Tiny", "recipe": "whispercpp"}],
            "engines": [{"name": "public"}, {"name": "finance"}],
        });
        let given = json!({"models": ["Qwen3-0.6B-GGUF"], "hostKinds": {"cpu": {}}});
        let dropped = Removals::dropped(&current, &given);
        assert_eq!(
            dropped,
            Removals {
                models: vec!["Whisper-Tiny".to_owned()],
                engines: Vec::new(),
            }
        );
        let refused = dropped
            .clone()
            .allowed(Plan(Vec::new()), false)
            .unwrap_err();
        assert!(refused.contains("removes models Whisper-Tiny"), "{refused}");
        let allowed = dropped.allowed(Plan(Vec::new()), true).unwrap();
        assert!(
            matches!(allowed.0.first(), Some(Step::Removes(_))),
            "{allowed}"
        );
        let engines = Removals::dropped(&current, &json!({"engines": [{"name": "public"}]}));
        assert_eq!(engines.engines, ["finance"]);
        assert_eq!(
            Removals::dropped(&current, &json!({"hostKinds": {}})),
            Removals::default()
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

    #[cfg(unix)]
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
        let planned = plan(&linux(), &options, &linux_settings(flags), None)
            .unwrap()
            .0;
        golden("install-no-k3s", &planned);
        // Where a plugin already runs, l8s neither downloads nor checks the chart of its own.
        let fetches = planned.0.iter().any(|step| match step {
            Step::Run(run) => run.argv.iter().any(|a| a.contains("k8s-device-plugin")),
            Step::Check { path, .. } => path.display().to_string().contains("amd-gpu-"),
            _ => false,
        });
        assert!(!fetches, "{planned}");
    }

    #[test]
    fn windows_starts_rancher_desktop_and_runs_on_the_cpu() {
        let host = Host {
            os: Os::Windows,
            arch: "x86_64",
            login: "alice".to_owned(),
            render_gid: None,
            panic_unit: false,
            gpus: Vec::new(),
            gpu_isolation_rule: GpuRule::Absent,
            kernel_before: Some(KERNEL_DEFAULTS.to_owned()),
            proxy: None,
            gpu_memory_mib: None,
            address: None,
            registries: Existing::default(),
            k3s: K3sHere::None,
        };
        let options = Options {
            models: vec!["Qwen3-4B-Instruct-2507-GGUF".to_owned()],
            gateway_image: Some("l8s-gateway:dev".to_owned()),
            lemonade_image: Some("l8s-lemonade:dev".to_owned()),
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
    fn an_arm_host_installs_k3s_on_the_cpu_alone_and_rancher_desktop_not_at_all() {
        let on_cpu = Options {
            cpu: true,
            ..Options::default()
        };
        let elsewhere = Options {
            no_k3s: true,
            ..Options::default()
        };
        for os in [Os::Linux, Os::Windows] {
            let arm = Host {
                os,
                arch: "aarch64",
                ..linux()
            };
            let refused = plan(
                &arm,
                &Options::default(),
                &linux_settings(local_chart()),
                None,
            )
            .unwrap_err();
            assert!(
                refused.contains("x86-64 only")
                    && refused.contains("--cpu")
                    && refused.contains("--no-k3s"),
                "{refused}"
            );
            assert!(plan(&arm, &elsewhere, &linux_settings(local_chart()), None).is_ok());
            let cpu = plan(&arm, &on_cpu, &linux_settings(local_chart()), None);
            assert_eq!(cpu.is_ok(), os == Os::Linux, "{os:?}: {:?}", cpu.err());
        }
    }

    #[test]
    fn no_panic_reboot_is_refused_where_l8s_installs_no_k3s() {
        let hang = |no_k3s| Options {
            panic: Panic::Hang,
            no_k3s,
            ..Options::default()
        };
        let windows = Host {
            os: Os::Windows,
            ..linux()
        };
        for (host, options) in [(linux(), hang(true)), (windows.clone(), hang(false))] {
            let refused = plan(&host, &options, &linux_settings(local_chart()), None).unwrap_err();
            assert!(refused.contains("--no-panic-reboot"), "{refused}");
        }
        assert!(plan(&linux(), &hang(false), &linux_settings(local_chart()), None).is_ok());
        let open = |no_k3s| Options {
            gpu_isolation: GpuIsolation::Off,
            no_k3s,
            ..Options::default()
        };
        for (host, options) in [(linux(), open(true)), (windows, open(false))] {
            assert_eq!(
                plan(&host, &options, &linux_settings(local_chart()), None).unwrap_err(),
                NOT_HERE
            );
        }
        assert!(plan(&linux(), &open(false), &linux_settings(local_chart()), None).is_ok());
    }

    #[test]
    fn the_chart_gets_the_shell_s_proxy_with_no_k3s_too_but_not_in_rancher_desktop() {
        let options = Options {
            no_k3s: true,
            ..Options::default()
        };
        let behind = |os| Host {
            os,
            proxy: Some(proxy()),
            ..linux()
        };
        let settings = linux_settings(local_chart());
        let elsewhere = plan(&behind(Os::Linux), &options, &settings, None)
            .unwrap()
            .0
            .to_string();
        // Joined and quoted as the plan does, so Windows' separator passes too.
        let values = settings.dirs.cache.join("proxy-values.json");
        let given = format!("-f {}", quote(&values.display().to_string()));
        assert!(elsewhere.contains(&given), "{given} in {elsewhere}");
        assert_eq!(
            format!("-f {}", quote(r"/home/alice/.cache/l8s\proxy-values.json")),
            r"-f '/home/alice/.cache/l8s\proxy-values.json'"
        );
        assert!(!elsewhere.contains("l8s-proxy.env"), "{elsewhere}");
        let rancher_desktop = plan(
            &behind(Os::Windows),
            &Options::default(),
            &linux_settings(local_chart()),
            None,
        )
        .unwrap()
        .0
        .to_string();
        assert!(
            !rancher_desktop.contains("proxy-values"),
            "{rancher_desktop}"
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
            arch: "x86_64",
            login: "alice".to_owned(),
            render_gid: None,
            panic_unit: false,
            gpus: Vec::new(),
            gpu_isolation_rule: GpuRule::Absent,
            kernel_before: Some(KERNEL_DEFAULTS.to_owned()),
            proxy: None,
            gpu_memory_mib: None,
            address: None,
            registries: Existing::default(),
            k3s: K3sHere::None,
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
            let (_, chart) = steps
                .split_once("upgrade --install --skip-crds lemonade ")
                .unwrap();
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
                .args(["--set", "gateway.image=l8s-gateway:test"])
                .args(["--set", "slimImage=l8s-lemonade:test", "--set-json"])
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
    fn a_device_plugin_found_is_left_as_it_is_even_when_l8s_can_t_read_kube_system_s_releases() {
        let rocm: DaemonSet = serde_json::from_value(json!({
            "metadata": {"namespace": "gpu-operator", "name": "amdgpu-device-plugin-daemonset"},
            "spec": {
                "selector": {"matchLabels": {"app": "amdgpu-dp"}},
                "template": {"spec": {"containers": [{"name": "c", "image": "docker.io/rocm/k8s-device-plugin:1.31.0.9"}]}}
            }
        }))
        .unwrap();
        let forbidden = "secrets is forbidden".to_owned();
        assert_eq!(
            device_plugin_runs(&[], std::slice::from_ref(&rocm), Err(&forbidden)),
            Ok(Some(
                "DaemonSet gpu-operator/amdgpu-device-plugin-daemonset".to_owned()
            ))
        );
        // With no plugin found, a release l8s can't read could be one it would upgrade over.
        assert_eq!(
            device_plugin_runs(&[], &[], Err(&forbidden)),
            Err(forbidden)
        );
        assert_eq!(device_plugin_runs(&[], &[], Ok(&[])), Ok(None));
    }

    #[test]
    fn only_the_newest_revision_of_amd_gpu_says_whether_l8s_installed_it() {
        // As Helm keeps them: l8s's revision, kept by helm uninstall --keep-history, then an
        // operator's helm install --replace, as revision 2, without l8s's label.
        let revision = |version: u32, status: &str, ours: bool| -> Secret {
            let mut labels = json!({"name": DEVICE_PLUGIN_RELEASE, "owner": "helm",
                "status": status, "version": version.to_string()});
            if ours {
                labels[INSTALLED_BY] = json!("l8s");
            }
            serde_json::from_value(json!({"metadata": {"namespace": "kube-system",
                "name": format!("sh.helm.release.v1.amd-gpu.v{version}"), "labels": labels}}))
            .unwrap()
        };
        let replaced = [
            revision(2, "deployed", false),
            revision(1, "uninstalled", true),
        ];
        assert!(
            device_plugin_runs(&[], &[], Ok(&replaced)).is_err(),
            "l8s would upgrade over an operator's amd-gpu"
        );
        let upgraded = [revision(9, "deployed", true), revision(10, "failed", true)];
        assert_eq!(device_plugin_runs(&[], &[], Ok(&upgraded)), Ok(None));
    }

    #[test]
    fn a_device_plugin_already_on_the_cluster_is_found_by_its_image_or_its_nodes_resource() {
        let daemon_set = |namespace: &str, name: &str, release: Option<&str>| -> DaemonSet {
            serde_json::from_value(json!({
                "metadata": {
                    "namespace": namespace,
                    "name": name,
                    "annotations": release.map(|release| json!({
                        "meta.helm.sh/release-name": release,
                        "meta.helm.sh/release-namespace": namespace
                    }))
                },
                "spec": {
                    "selector": {"matchLabels": {"app": name}},
                    "template": {"spec": {"containers": [{"name": "c", "image": "docker.io/rocm/k8s-device-plugin:1.31.0.9"}]}}
                }
            }))
            .unwrap()
        };
        let node = |name: &str, allocatable: Value| -> Node {
            serde_json::from_value(
                json!({"metadata": {"name": name}, "status": {"capacity": allocatable, "allocatable": allocatable}}),
            )
            .unwrap()
        };
        let other: DaemonSet = serde_json::from_value(json!({
            "metadata": {"namespace": "kube-system", "name": "kube-proxy"},
            "spec": {
                "selector": {"matchLabels": {"app": "kube-proxy"}},
                "template": {"spec": {"containers": [{"name": "c", "image": "registry.k8s.io/kube-proxy:v1.36.4"}]}}
            }
        }))
        .unwrap();
        let rocm = daemon_set("kube-system", "amdgpu-device-plugin-daemonset", None);
        let ours = daemon_set(
            "kube-system",
            "amd-gpu-device-plugin-daemonset",
            Some("amd-gpu"),
        );
        let cpu = node("cpu", json!({"cpu": "16"}));
        let gpu = node("gpu", json!({"amd.com/gpu-pro-w7900": "1"}));
        assert_eq!(
            amd_device_plugin(
                std::slice::from_ref(&cpu),
                std::slice::from_ref(&other),
                false
            ),
            None
        );
        assert_eq!(
            amd_device_plugin(
                std::slice::from_ref(&cpu),
                &[other.clone(), rocm.clone()],
                false
            ),
            Some("DaemonSet kube-system/amdgpu-device-plugin-daemonset".to_owned())
        );
        assert_eq!(
            amd_device_plugin(
                &[cpu.clone(), gpu.clone()],
                std::slice::from_ref(&other),
                false
            ),
            Some("Node gpu".to_owned())
        );
        assert_eq!(
            amd_device_plugin(
                &[node("gone", json!({"amd.com/gpu": "0"}))],
                std::slice::from_ref(&other),
                false
            ),
            None
        );
        // A plugin gone leaves its GPU in the Node's capacity, but none allocatable.
        let stale: Node = serde_json::from_value(json!({
            "metadata": {"name": "stale"},
            "status": {"capacity": {"amd.com/gpu": "1"}, "allocatable": {"amd.com/gpu": "0"}}
        }))
        .unwrap();
        assert_eq!(
            amd_device_plugin(&[stale], std::slice::from_ref(&other), false),
            None
        );
        // l8s's own release, labeled so, is upgraded: neither its DaemonSet nor the GPU it offers counts.
        assert_eq!(
            amd_device_plugin(
                std::slice::from_ref(&gpu),
                std::slice::from_ref(&ours),
                true
            ),
            None
        );
        assert_eq!(
            amd_device_plugin(std::slice::from_ref(&gpu), &[ours.clone(), rocm], true),
            Some("DaemonSet kube-system/amdgpu-device-plugin-daemonset".to_owned())
        );
        // A release named amd-gpu that l8s didn't label is someone else's.
        assert_eq!(
            amd_device_plugin(
                std::slice::from_ref(&gpu),
                std::slice::from_ref(&ours),
                false
            ),
            Some("DaemonSet kube-system/amd-gpu-device-plugin-daemonset".to_owned())
        );
    }

    #[test]
    fn a_pending_release_is_freed_by_the_last_revision_helm_deployed() {
        let history = |statuses: &[&str]| -> Vec<Value> {
            statuses
                .iter()
                .zip(1..)
                .map(|(status, revision)| json!({"revision": revision, "status": status}))
                .collect()
        };
        // l8s's own kubeconfig, which plain helm doesn't read, and a context it pinned.
        let pinned = |namespace: &str| {
            linux_settings(Flags {
                kubeconfig: Some(PathBuf::from("/home/alice/.config/l8s/kubeconfig")),
                context: Some("l8s's cluster".to_owned()),
                namespace: Some(namespace.to_owned()),
                ..Flags::default()
            })
        };
        let flags = |namespace: &str| {
            format!(
                "--namespace {namespace} --kubeconfig /home/alice/.config/l8s/kubeconfig --kube-context 'l8s'\\''s cluster'"
            )
        };
        // A rollback that stopped after the upgrade it undid failed: a bare rollback would return to 3.
        let advice = release_advice(
            "pending-rollback",
            &history(&["superseded", "deployed", "failed", "pending-rollback"]),
            &pinned("lemonade"),
            false,
        );
        assert!(
            advice.contains(&format!(
                "revision 2, the last Helm deployed, with helm rollback lemonade 2 {},",
                flags("lemonade")
            )),
            "{advice}"
        );
        let advice = release_advice(
            "pending-upgrade",
            &history(&["failed", "pending-upgrade"]),
            &pinned("lemonade"),
            false,
        );
        assert!(
            advice.contains(&format!(
                "from helm history lemonade {0}, with helm rollback lemonade {0} <revision>",
                flags("lemonade")
            )),
            "{advice}"
        );
        let advice = release_advice(
            "uninstalling",
            &history(&["uninstalling"]),
            &pinned("ai"),
            false,
        );
        assert!(
            advice.contains("as uninstalling")
                && advice.contains(&format!(
                    "finish the uninstall with helm uninstall lemonade {}",
                    flags("ai")
                )),
            "{advice}"
        );
        let advice = release_advice(
            "pending-install",
            &history(&["pending-install"]),
            &pinned("ai"),
            false,
        );
        assert!(
            advice.contains(&format!(
                "remove it with helm uninstall lemonade {}",
                flags("ai")
            )),
            "{advice}"
        );
        // On a rerun over K3s, through K3s's own kubeconfig, which only root reads, not the copy l8s
        // checked through, which it deletes.
        let k3s = linux_settings(Flags {
            kubeconfig: Some(PathBuf::from(K3S_KUBECONFIG)),
            ..Flags::default()
        });
        let advice = release_advice(
            "pending-upgrade",
            &history(&["deployed", "pending-upgrade"]),
            &k3s,
            true,
        );
        assert!(
            advice.contains("with sudo helm rollback lemonade 1 --namespace lemonade --kubeconfig /etc/rancher/k3s/k3s.yaml,"),
            "{advice}"
        );
    }

    #[tokio::test]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG, and Helm"]
    async fn a_cpu_install_again_keeps_the_slots_the_release_s_values_gave() {
        let kubeconfig = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let dir = std::env::temp_dir().join(format!("l8s-cpu-slots-{}", std::process::id()));
        let installed = settings(
            Flags {
                kubeconfig: Some(PathBuf::from(kubeconfig)),
                namespace: Some("default".to_owned()),
                release: Some(format!("l8s-slots-{}", std::process::id())),
                ..local_chart()
            },
            &dir.join("config").display().to_string(),
            &dir.join("cache").display().to_string(),
        );
        let options = Options {
            no_k3s: true,
            cpu: true,
            ..Options::default()
        };
        let cpu = installed
            .dirs
            .cache
            .join(format!("cpu-values.default.{}.json", installed.release));
        // The step that writes the CPU's values, as l8s install --cpu plans it.
        let slots = Plan(
            plan(&linux(), &options, &installed, None)
                .unwrap()
                .0
                .0
                .into_iter()
                .filter(|step| step.to_string().starts_with(&cpu.display().to_string()))
                .collect(),
        );
        assert_eq!(slots.0.len(), 1, "{slots}");
        let written = || async {
            slots.run(&installed).await.unwrap();
            serde_json::from_str::<Value>(&fs::read_to_string(&cpu).unwrap()).unwrap()
        };
        // A first install's.
        let first = written().await;
        // A release whose values, as from l8s install --cpu --values slots.yaml, set 8.
        fs::create_dir_all(dir.join("chart/templates")).unwrap();
        fs::write(
            dir.join("chart/Chart.yaml"),
            "apiVersion: v2\nname: slots\nversion: 0.1.0\n",
        )
        .unwrap();
        let chart = dir.join("chart").display().to_string();
        let release = installed.release.clone();
        helm_output(
            &installed,
            &["install", &release, &chart, "--set", "engineParallel=8"],
        )
        .unwrap();
        let again = written().await;
        helm_output(&installed, &["uninstall", &release]).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(first, json!({"engineParallel": 2}));
        assert_eq!(again, json!({}));
    }

    #[tokio::test]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG, and Helm"]
    async fn no_k3s_installs_no_device_plugin_where_it_can_t_list_daemon_sets() {
        let kubeconfig = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let dir = std::env::temp_dir().join(format!("l8s-unlisted-{}", std::process::id()));
        let user = format!("l8s-no-daemon-sets-{}", std::process::id());
        let admin = settings(
            Flags {
                kubeconfig: Some(PathBuf::from(&kubeconfig)),
                ..local_chart()
            },
            &dir.join("config").display().to_string(),
            &dir.join("cache").display().to_string(),
        );
        let client = admin.client(false).await.unwrap();
        // A user who may list Nodes and Helm's releases in kube-system, but not DaemonSets.
        let allowed = |scope: &str| -> Value {
            match scope {
                "cluster" => {
                    json!([{"apiGroups": [""], "resources": ["nodes"], "verbs": ["list"]}])
                }
                _ => json!([{"apiGroups": [""], "resources": ["secrets"], "verbs": ["list"]}]),
            }
        };
        let subjects =
            json!([{"kind": "User", "name": user, "apiGroup": "rbac.authorization.k8s.io"}]);
        let cluster_roles = Api::<k8s_openapi::api::rbac::v1::ClusterRole>::all(client.clone());
        let cluster_bindings =
            Api::<k8s_openapi::api::rbac::v1::ClusterRoleBinding>::all(client.clone());
        let roles =
            Api::<k8s_openapi::api::rbac::v1::Role>::namespaced(client.clone(), "kube-system");
        let bindings = Api::<k8s_openapi::api::rbac::v1::RoleBinding>::namespaced(
            client.clone(),
            "kube-system",
        );
        let post = kube::api::PostParams::default();
        let role_ref = |kind: &str| json!({"kind": kind, "name": user, "apiGroup": "rbac.authorization.k8s.io"});
        cluster_roles
            .create(
                &post,
                &serde_json::from_value(
                    json!({"metadata": {"name": user}, "rules": allowed("cluster")}),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        cluster_bindings.create(&post, &serde_json::from_value(json!({"metadata": {"name": user}, "subjects": subjects, "roleRef": role_ref("ClusterRole")})).unwrap()).await.unwrap();
        roles
            .create(
                &post,
                &serde_json::from_value(
                    json!({"metadata": {"name": user}, "rules": allowed("kube-system")}),
                )
                .unwrap(),
            )
            .await
            .unwrap();
        bindings.create(&post, &serde_json::from_value(json!({"metadata": {"name": user}, "subjects": subjects, "roleRef": role_ref("Role")})).unwrap()).await.unwrap();
        // The test cluster's kubeconfig, as that user.
        let mut config: Value =
            serde_saphyr::from_str(&fs::read_to_string(&kubeconfig).unwrap()).unwrap();
        for entry in config["users"].as_array_mut().unwrap() {
            entry["user"]["as"] = json!(user);
        }
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("kubeconfig"), config.to_string()).unwrap();
        let limited = Settings {
            kubeconfig: Some(dir.join("kubeconfig")),
            ..admin.clone()
        };
        let options = Options {
            no_k3s: true,
            ..Options::default()
        };
        let (Plan(steps), installed) = plan(&linux(), &options, &limited, None).unwrap();
        let Some(Step::Kube(Kube::DevicePlugin(plugin))) = steps
            .into_iter()
            .find(|step| matches!(step, Step::Kube(Kube::DevicePlugin(_))))
        else {
            panic!("no device plugin step")
        };
        let archive = plugin.archive.clone();
        let ran = Plan(vec![Step::Kube(Kube::DevicePlugin(plugin))])
            .run(&installed)
            .await;
        let delete = kube::api::DeleteParams::default();
        cluster_bindings.delete(&user, &delete).await.unwrap();
        cluster_roles.delete(&user, &delete).await.unwrap();
        bindings.delete(&user, &delete).await.unwrap();
        roles.delete(&user, &delete).await.unwrap();
        let fetched = archive.exists();
        let _ = fs::remove_dir_all(&dir);
        let refused = ran.unwrap_err();
        assert!(
            refused.contains("as listing DaemonSets failed"),
            "{refused}"
        );
        assert!(
            !fetched,
            "l8s fetched the plugin's chart though it couldn't tell none runs"
        );
    }

    #[tokio::test]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG, Helm, and the internet"]
    async fn no_k3s_installs_amd_s_device_plugin_only_where_none_runs() {
        let kubeconfig = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let dir = std::env::temp_dir().join(format!("l8s-device-plugin-{}", std::process::id()));
        let flags = Flags {
            kubeconfig: Some(PathBuf::from(kubeconfig)),
            ..local_chart()
        };
        let settings = settings(
            flags,
            &dir.join("config").display().to_string(),
            &dir.join("cache").display().to_string(),
        );
        let options = Options {
            no_k3s: true,
            ..Options::default()
        };
        let (Plan(steps), installed) = plan(&linux(), &options, &settings, None).unwrap();
        // The device plugin's step alone, which fetches, checks, and installs its chart.
        let device_plugin = Plan(
            steps
                .into_iter()
                .filter(|step| matches!(step, Step::Kube(Kube::DevicePlugin(_))))
                .collect(),
        );
        assert_eq!(device_plugin.0.len(), 1, "{device_plugin}");
        let client = installed.client(false).await.unwrap();
        let ours = || async {
            Api::<DaemonSet>::namespaced(client.clone(), "kube-system")
                .get_opt("amd-gpu-device-plugin-daemonset")
                .await
                .unwrap()
        };
        let kube_system = Settings {
            namespace: "kube-system".to_owned(),
            ..installed.clone()
        };
        let helm = |args: &[&str]| helm_output(&kube_system, args).unwrap();
        let revisions = || {
            serde_json::from_str::<Vec<Value>>(&helm(&["history", "amd-gpu", "-o", "json"]))
                .unwrap()
                .len()
        };

        device_plugin.run(&installed).await.unwrap();
        assert!(ours().await.is_some(), "with no plugin, l8s installed none");
        // Run again, as a later l8s install does, l8s upgrades its own release.
        device_plugin.run(&installed).await.unwrap();
        let upgraded = revisions();
        helm(&["uninstall", "amd-gpu", "--wait"]);
        assert_eq!(upgraded, 2, "a second run left l8s's own plugin as it was");

        // Another release under the name, of a chart with no objects, so no plugin runs. In this
        // test, not one of its own, since tests run at once and the name is the cluster's.
        let theirs = dir.join("theirs");
        fs::create_dir_all(&theirs).unwrap();
        let chart = "apiVersion: v2\nname: x\nversion: 1.0.0\n";
        fs::write(theirs.join("Chart.yaml"), chart).unwrap();
        helm(&["install", "amd-gpu", &theirs.display().to_string()]);
        let ran = device_plugin.run(&installed).await;
        let left = revisions();
        helm(&["uninstall", "amd-gpu", "--wait"]);
        let refused = ran.unwrap_err();
        let named = refused.contains("a Helm release named amd-gpu, which l8s didn't install");
        assert!(named && left == 1, "{refused} ({left})");

        let namespace = "l8s-install-test-device-plugin";
        let namespaces = Api::<k8s_openapi::api::core::v1::Namespace>::all(client.clone());
        namespaces
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(json!({"metadata": {"name": namespace}})).unwrap(),
            )
            .await
            .unwrap();
        let rocm: DaemonSet = serde_json::from_value(json!({
            "metadata": {"name": "amdgpu-device-plugin-daemonset"},
            "spec": {"selector": {"matchLabels": {"app": "amdgpu-dp"}}, "template": {
                "metadata": {"labels": {"app": "amdgpu-dp"}},
                "spec": {"nodeSelector": {"l8s-install-test": "no-such-node"},
                    "containers": [{"name": "dp", "image": "docker.io/rocm/k8s-device-plugin:1.31.0.9"}]}
            }}
        }))
        .unwrap();
        Api::<DaemonSet>::namespaced(client.clone(), namespace)
            .create(&kube::api::PostParams::default(), &rocm)
            .await
            .unwrap();
        let ran = device_plugin.run(&installed).await;
        let second = ours().await;
        if second.is_some() {
            helm(&["uninstall", "amd-gpu", "--wait"]);
        }
        namespaces
            .delete(namespace, &kube::api::DeleteParams::default())
            .await
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
        ran.unwrap();
        assert!(
            second.is_none(),
            "beside ROCm's own DaemonSet, l8s installed a second plugin"
        );
    }

    #[tokio::test]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG, and Helm"]
    async fn a_release_a_killed_helm_left_pending_install_is_named_with_how_to_free_it() {
        let kubeconfig = std::env::var("L8S_KUBECONFIG")
            .expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let dir = std::env::temp_dir().join(format!("l8s-pending-{}", std::process::id()));
        let chart = dir.join("stuck");
        fs::create_dir_all(chart.join("templates")).unwrap();
        fs::write(
            chart.join("Chart.yaml"),
            "apiVersion: v2\nname: stuck\nversion: 0.1.0\n",
        )
        .unwrap();
        // A pre-install hook whose image never pulls, so Helm waits on it until it's killed.
        fs::write(
            chart.join("templates/hook.yaml"),
            "apiVersion: batch/v1\nkind: Job\nmetadata:\n  name: stuck\n  annotations:\n    helm.sh/hook: pre-install\nspec:\n  template:\n    spec:\n      restartPolicy: Never\n      containers:\n        - name: stuck\n          image: registry.invalid/l8s-test/never:0\n",
        )
        .unwrap();
        let namespace = "l8s-install-test-pending";
        let settings = Settings {
            namespace: namespace.to_owned(),
            release: "stuck".to_owned(),
            ..settings(
                Flags {
                    kubeconfig: Some(PathBuf::from(&kubeconfig)),
                    chart: Some(chart.display().to_string()),
                    ..Flags::default()
                },
                &dir.join("config").display().to_string(),
                &dir.join("cache").display().to_string(),
            )
        };
        let mut install = Command::new("helm")
            .args([
                "install",
                "stuck",
                &chart.display().to_string(),
                "--create-namespace",
            ])
            .args(settings.helm_flags())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let client = settings.client(false).await.unwrap();
        let jobs = Api::<k8s_openapi::api::batch::v1::Job>::namespaced(client.clone(), namespace);
        while jobs.get_opt("stuck").await.ok().flatten().is_none() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        install.kill().unwrap();
        install.wait().unwrap();

        let refused = upgrade_with(&settings, None, Vec::<String>::new())
            .unwrap()
            .run(&settings)
            .await;
        // As a rerun on K3s checks, through a copy of K3s's own kubeconfig, which goes with a refusal.
        let here = dir.join("k3s-here.yaml");
        fs::copy(settings.kubeconfig.as_ref().unwrap(), &here).unwrap();
        let refused_here = Plan(vec![Step::Release(Some(here.clone()))])
            .run(&Settings {
                kubeconfig: None,
                ..settings.clone()
            })
            .await;
        let copy_left = here.exists();
        let _ = helm_output(&settings, &["uninstall", "stuck", "--no-hooks"]);
        let _ = Api::<k8s_openapi::api::core::v1::Namespace>::all(client)
            .delete(namespace, &kube::api::DeleteParams::default())
            .await;
        let _ = fs::remove_dir_all(&dir);
        let refused = refused.unwrap_err();
        assert!(
            refused.contains(&format!(
                "Helm holds release stuck in {namespace} as pending-install"
            )),
            "{refused}"
        );
        assert!(
            refused.contains(&format!(
                "helm uninstall stuck --namespace {namespace} --kubeconfig "
            )),
            "{refused}"
        );
        let refused_here = refused_here.unwrap_err();
        assert!(
            refused_here.contains(&format!(
                "Helm holds release stuck in {namespace} as pending-install"
            )) && refused_here.contains(&format!(
                "sudo helm uninstall stuck --namespace {namespace} --kubeconfig {K3S_KUBECONFIG}"
            )),
            "{refused_here}"
        );
        assert!(
            !copy_left,
            "the copy of the kubeconfig stayed after the refusal"
        );
    }

    #[test]
    fn a_cluster_below_the_chart_s_kubernetes_is_refused() {
        assert_eq!(check_kubernetes_version("1", "36", "v1.36.4"), Ok(()));
        assert_eq!(
            check_kubernetes_version("1", "37+", "v1.37.2-gke.1"),
            Ok(())
        );
        assert_eq!(check_kubernetes_version("2", "0", "v2.0.0"), Ok(()));
        assert_eq!(check_kubernetes_version("", "", "v1.37.2+k3s1"), Ok(()));
        assert!(check_kubernetes_version("", "", "v1.35.2+k3s1").is_err());
        let refused = check_kubernetes_version("1", "35", "v1.35.1").unwrap_err();
        assert!(
            refused.contains("runs Kubernetes 1.35, and Lemonnetes needs 1.36 or later"),
            "{refused}"
        );
        assert!(check_kubernetes_version("1", "x", "").is_err());
        let chart = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes/Chart.yaml"),
        )
        .unwrap();
        let (major, minor) = KUBERNETES_MINIMUM;
        assert!(
            chart.contains(&format!("kubeVersion: \">={major}.{minor}.0-0\"")),
            "Chart.yaml's kubeVersion differs from KUBERNETES_MINIMUM"
        );
    }

    #[test]
    fn helm_versions_parse_from_helm_version_short() {
        assert_eq!(helm_version("v3.22.1+g8cfa3c3"), Some((3, 22, 1)));
        assert_eq!(helm_version("v4.3.2+g8346aaa"), Some((4, 3, 2)));
        assert_eq!(helm_version("v3.17.0"), Some((3, 17, 0)));
        assert_eq!(helm_version("v3.15.0-rc.1+gabc"), Some((3, 15, 0)));
        assert_eq!(helm_version("3.17.0"), None);
        assert_eq!(helm_version("v3.17"), None);
        assert_eq!(helm_version("v3.17.0.1"), None);
        assert_eq!(helm_version("v3.x.0"), None);
        assert_eq!(helm_version(""), None);
    }

    #[test]
    fn helm_below_the_minimum_stops_the_plan() {
        for new_enough in ["v3.17.0+g301108e", "v3.22.1+g8cfa3c3", "v4.0.0+g99cd196"] {
            assert_eq!(check_helm_version(new_enough), Ok(()));
        }
        let refused = [
            "v3.16.4+g7877b45",
            "v3.13.3+gc8b9489",
            "v3.0.0+ge29ce2a",
            "Client: v2.17.0+ga690bad",
        ]
        .map(|old| check_helm_version(old).unwrap_err())
        .join("\n");
        golden("helm-too-old", &format!("{refused}\n"));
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
