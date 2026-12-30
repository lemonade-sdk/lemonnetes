//! K3s on this host: its pinned installer and flags, the kubelet's kernel settings, the audit log,
//! and the networks.

use std::fs;
use std::net::Ipv4Addr;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use k8s_openapi::api::core::v1::Node;
use k8s_openapi::api::networking::v1::ServiceCIDR;
use kube::Api;
use kube::api::ListParams;
use serde_json::Value;

use crate::cmd::install::Host;
use crate::config::{K3sOrigin, Settings};
use crate::host::proxy::{K3S_PROXY_ENV, Proxy};
use crate::plan::{Input, Run, Step};

pub const K3S_VERSION: &str = "v1.37.2+k3s1";
/// K3s's install script at `K3S_VERSION`'s tag.
pub const K3S_INSTALL_SH_SHA256: &str =
    "ed01f89fd977bf20ac1516bbebf8370bf3ddbaa55dac8aba610956a4c78cc00b";
pub const K3S_KUBECONFIG: &str = "/etc/rancher/k3s/k3s.yaml";
pub const K3S_DATA: &str = "/var/lib/rancher/k3s";
pub const K3S_BINARY: &str = "/usr/local/bin/k3s";
/// The kubelet's flags on every host, one a line, after K3s's CIS hardening guide: the kernel
/// settings it needs checked rather than set; a PID cap per pod, so a fork bomb in an agent or a
/// sandbox can't take the host's PIDs; the container runtime's seccomp profile for every pod; and
/// only TLS ciphers with forward secrecy and authenticated encryption.
const K3S_KUBELET: &str = include_str!("../host/k3s/kubelet.args");
/// The K3s server's own flags, after K3s's CIS hardening guide, one a line, as CI's K3s takes them
/// too.
pub const K3S_SERVER_ARGS: &str = include_str!("../host/k3s/server.args");
/// The kernel settings the kubelet sets itself unless `--protect-kernel-defaults` has it only
/// check them, all six, though K3s's hardening guide lists four.
pub const KUBELET_SYSCTLS: &str = include_str!("../host/k3s/90-kubelet.conf");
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
/// The drop-in that raises the locked memory K3s gives its pods from 8 MiB, under which
/// `FastFlowLM` refuses the NPU, for `l8s install --npu`.
pub const NPU_MEMLOCK: &str = "/etc/systemd/system/k3s.service.d/l8s-npu-memlock.conf";
pub const NPU_MEMLOCK_LIMIT: &str = "[Service]\nLimitMEMLOCK=1G\n";
/// The K3s server's own directory, which K3s keeps for root alone and `k3s-uninstall.sh` removes with the
/// cluster, and the files the API server
/// reads there, at the paths K3s's hardening guide gives them.
pub const K3S_SERVER: &str = "/var/lib/rancher/k3s/server";
pub const K3S_AUDIT_POLICY: &str = "/var/lib/rancher/k3s/server/audit.yaml";
pub const K3S_ADMISSION: &str = "/var/lib/rancher/k3s/server/psa.yaml";
/// Each request's metadata, its user, verb, object, and answer's code, never a body, so a Secret's
/// value never reaches the log; Leases, which every host and controller renews every few seconds,
/// would crowd out the rest.
pub const AUDIT_POLICY: &str = include_str!("../host/k3s/audit.yaml");
/// The days the audit log keeps by default.
pub const AUDIT_DAYS: u32 = 14;
/// The audit log an idle install writes a day, measured on K3s, and the size its files rotate at.
const AUDIT_MB_A_DAY: u32 = 76;
const AUDIT_FILE_MB: u32 = 100;
pub const AUDIT_GATEWAY: &str = "system:serviceaccount:lemonade:lemonade-gateway";
pub const AUDIT_NAMESPACES: &str = r#"namespaces: ["lemonade", ""]"#;
/// Restricted Pod Security in every namespace that doesn't set its own, but kube-system, where
/// K3s's and the device plugin's pods run; and a cap on the events the API server takes.
pub const ADMISSION: &str = include_str!("../host/k3s/psa.yaml");
/// The pods' and Services' networks, in 198.18.0.0/15, which RFC 2544 reserves for benchmarking: no
/// VPN or Wi-Fi hands a client an address there, so no client's replies take the host's route to them.
pub const K3S_NETWORKS: &str =
    "--cluster-cidr=198.18.0.0/16 --service-cidr=198.19.0.0/17 --cluster-dns=198.19.0.10";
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

/// The `CURL_HOME` of K3s's install script, whose `.curlrc` holds `CURL_RETRIES`: root's own, so no
/// other process of yours can change what root's curl does.
pub const K3S_CURL_HOME: &str = "/etc/rancher/k3s/l8s-curl";
/// curl's retries for a download that GitHub, say, fails or stalls for a while, which K3s's install
/// script doesn't ask for itself: a transfer under 1 KiB/s for 20 s stops, and is tried again.
const CURL_RETRIES: &str =
    "retry = 5\nretry-all-errors\nconnect-timeout = 20\nspeed-limit = 1024\nspeed-time = 20\n";
/// `CURL_RETRIES` as flags, for l8s's own downloads.
pub const CURL_RETRY_FLAGS: [&str; 9] = [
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
/// The K3s a host already has.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum K3sHere {
    #[default]
    None,
    /// A K3s server, at its binary's minor, patch, and K3s build, if `k3s --version` gives them.
    Server(Option<(u32, u32, u32)>),
    /// K3s's binary or data, with no server's kubeconfig: an agent, or what's left of one.
    NoServer,
}

impl K3sHere {
    pub fn this() -> Self {
        if Path::new(K3S_KUBECONFIG).exists() {
            let shown = Command::new(K3S_BINARY).arg("--version").output().ok();
            Self::Server(shown.and_then(|shown| {
                let text = String::from_utf8_lossy(&shown.stdout).into_owned();
                text.split_whitespace().nth(2).map(k3s_release)
            }))
        } else if Path::new(K3S_DATA).exists() || Path::new(K3S_BINARY).exists() {
            Self::NoServer
        } else {
            Self::None
        }
    }

    /// Refuses a K3s here that l8s install didn't create, as config.json's `recorded` origin says,
    /// and one its installer would take back, or on by more than one minor version.
    pub fn check(self, recorded: Option<K3sOrigin>) -> Result<(), String> {
        let release = match self {
            Self::None => return Ok(()),
            Self::NoServer => {
                return Err(format!(
                    "K3s is on this host ({K3S_DATA} or {K3S_BINARY} exists), but not a K3s server l8s can read ({K3S_KUBECONFIG} doesn't), as on a host l8s join added: install on the cluster your kubeconfig reaches with l8s install --no-k3s, or remove K3s with sudo k3s-agent-uninstall.sh, which deletes its pods and data, and run l8s install again"
                ));
            }
            Self::Server(_) if recorded.is_none() => {
                return Err("K3s already runs here, and l8s install didn't set it up: install Lemonnetes on it as it is with l8s install --no-k3s, or remove it and all it runs with sudo k3s-uninstall.sh, and run l8s install again".to_owned());
            }
            Self::Server(release) => release,
        };
        let (Some(here), pinned) = (release, k3s_release(K3S_VERSION)) else {
            return Ok(());
        };
        let version = format!("v1.{}.{}+k3s{}", here.0, here.1, here.2);
        if here > pinned {
            return Err(format!(
                "K3s {version} runs here, newer than this l8s's {K3S_VERSION}, and Kubernetes can't go back a version: run a newer l8s"
            ));
        }
        if here.0 + 1 < pinned.0 {
            return Err(format!(
                "K3s {version} runs here, and l8s install would take it to {K3S_VERSION}, more than one minor version at once, which Kubernetes doesn't support: upgrade it one minor version at a time first"
            ));
        }
        Ok(())
    }
}

/// A K3s version's minor, patch, and K3s build, such as (37, 2, 1) for v1.37.2+k3s1.
pub fn k3s_release(version: &str) -> (u32, u32, u32) {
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
pub fn route_source() -> Result<String, String> {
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

/// Stops if Helm holds the release on the K3s server already here pending, read through a copy of
/// its own kubeconfig, before K3s's installer restarts it.
pub fn k3s_here_steps(settings: &Settings) -> [Step; 3] {
    let here = settings.dirs.cache.join("k3s-here.yaml");
    let mut copy = Run::root(["cat", K3S_KUBECONFIG]);
    copy.stdout = Some(here.clone());
    [
        Step::Run(copy),
        Step::K3sNetworks(here.clone()),
        Step::Release(Some(here)),
    ]
}

/// Refuses the K3s that `kubeconfig` reaches unless its pods and Services are on
/// `K3S_NETWORKS`'s, which its installer gives it and which it can't move while it runs.
pub async fn check_networks(settings: &Settings, kubeconfig: &Path) -> Result<(), String> {
    let client = Settings {
        kubeconfig: Some(kubeconfig.to_owned()),
        context: None,
        ..settings.clone()
    }
    .client(false)
    .await?;
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| format!("reading the K3s here's Nodes: {e}"))?
        .items;
    let services = Api::<ServiceCIDR>::all(client)
        .get("kubernetes")
        .await
        .map_err(|e| format!("reading the K3s here's ServiceCIDR kubernetes: {e}"))?;
    if on_k3s_networks(&nodes, &services) {
        return Ok(());
    }
    Err(format!(
        "the K3s on this host runs its pods and Services outside {} and {}, the networks this l8s gives K3s, and K3s can't move a running cluster's: keep it with l8s install --no-k3s, or remove it with l8s uninstall, then l8s install sets it up on them",
        k3s_network("--cluster-cidr"),
        k3s_network("--service-cidr")
    ))
}

/// The flags K3s's installer gives the K3s server: its own, with an audit log kept `audit_days`,
/// the kubelet's for `panic`, and the networks. The log keeps as many files as twice an idle
/// install's days fill.
pub fn k3s_server_flags(panic: Panic, audit_days: u32) -> Vec<String> {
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
pub fn audit_policy(settings: &Settings) -> String {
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
pub fn k3s_server_steps(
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
