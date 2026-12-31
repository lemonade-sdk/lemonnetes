//! A plan: the steps a command takes, printed in full by `--dry-run`, with the ones that need
//! root first.

use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::fs;
use std::io::Write as _;
use std::io::{BufRead as _, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use aws_lc_rs::digest::{SHA256, digest};
use control::crd::{ModelDeployment, Session, Tool, ToolSpec};
use k8s_openapi::ByteString;
use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, StatefulSet};
use k8s_openapi::api::core::v1::{ConfigMap, Namespace, Node, Pod, Secret};
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;
use kube::api::{ApiResource, DeleteParams, DynamicObject, ListParams, ObjectMeta, Patch, PatchParams};
use kube::runtime::wait::await_condition;
use kube::{Api, Client};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::cluster::fits::{Fits, may_run_on};
use crate::cluster::helm::{HELM_VERSION, check_release, fetch_helm, helm_output, pinned};
use crate::cmd::install::{CPU_ENGINE_PARALLEL, DevicePluginKind, Removals};
use crate::cmd::node::Admission;
use crate::cmd::status::{self, condition};
use crate::cmd::uninstall::{
    delete_join_firewall_rules, delete_keys, delete_leftovers, delete_service_lb_label, pods_first, restore_kernel,
};
use crate::config::{File, Settings};
use crate::host::gpu::GPU_ISOLATION_RULE;
use crate::host::k3s::{KERNEL_BEFORE, KUBELET_SYSCTLS_FILE};
use crate::host::rancher_desktop::{
    RANCHER_DESKTOP_ENGINE, RANCHER_DESKTOP_KUBERNETES, check_rancher_desktop, rancher_desktop_settings,
};
use crate::progress::{self, Waiting};

pub const FIELD_MANAGER: &str = "l8s";
const PSA_ENFORCE: &str = "pod-security.kubernetes.io/enforce";
/// The annotation Helm writes on an object a release owns, naming the release.
const HELM_RELEASE: &str = "meta.helm.sh/release-name";
/// The label the CRD chart puts on each definition, naming its version.
const CHART_VERSION: &str = "l8s.lemonade-server.ai/chart-version";
const NODE_TIMEOUT: Duration = Duration::from_mins(5);
const ROLLOUT_TIMEOUT: Duration = Duration::from_mins(15);
const ENGINES_POLL: Duration = Duration::from_secs(2);

/// What a command reads on standard input.
#[derive(Clone, PartialEq, Eq)]
pub enum Input {
    /// A file l8s opens as you.
    File(PathBuf),
    /// Bytes l8s holds, such as a token, which the plan names as `shown` and never prints.
    Bytes { bytes: Vec<u8>, shown: String },
}

impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Input::File(path) => write!(f, "File({path:?})"),
            Input::Bytes { shown, .. } => write!(f, "Bytes({shown:?})"),
        }
    }
}

/// A command, run as you or, with `root`, through sudo. Root reads `stdin` from l8s and writes
/// `stdout` to l8s, so it never opens a file in your directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub root: bool,
    pub argv: Vec<String>,
    pub stdin: Option<Input>,
    /// The SHA-256 a `stdin` file must have: l8s reads it once, checks it, and passes on the
    /// bytes it checked.
    pub stdin_sha256: Option<&'static str>,
    /// Replaced only once the command succeeds, by a file only you may read.
    pub stdout: Option<PathBuf>,
    /// How long the command may run before l8s stops it, and says `stuck` of it. Root runs it under
    /// `timeout`, which stops everything it started, as root.
    pub deadline: Option<(Duration, &'static str)>,
    /// Takes the command's output and errors in place of l8s's own, which a command may hand on
    /// to a process that outlives l8s, as rdctl start does to Rancher Desktop.
    pub log: Option<PathBuf>,
}

impl Run {
    pub fn new(argv: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            root: false,
            argv: argv.into_iter().map(Into::into).collect(),
            stdin: None,
            stdin_sha256: None,
            stdout: None,
            deadline: None,
            log: None,
        }
    }

    pub fn root(argv: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            root: true,
            ..Self::new(argv)
        }
    }

    /// `argv`, under `timeout` when root runs it with a deadline: `timeout` signals the command's
    /// whole process group, then kills it 10 s on.
    fn command(&self) -> Vec<String> {
        match (self.root, self.deadline) {
            (true, Some((limit, _))) => ["timeout", "-k", "10"]
                .map(str::to_owned)
                .into_iter()
                .chain([limit.as_secs().to_string()])
                .chain(self.argv.iter().cloned())
                .collect(),
            _ => self.argv.clone(),
        }
    }

    /// Runs the command; while `waiting` spins, the command's output passes on through it, and
    /// its log's last line, if it has a log, says why it still waits.
    pub fn run(&self, waiting: Option<&Waiting>) -> Result<(), String> {
        // A root command runs on the terminal as it is, with the stage line cleared, so sudo asks
        // for its password there itself; the log holds only how it ended.
        if self.root && crate::console::staged() {
            let ran = crate::console::paused(|| self.execute(waiting));
            let ended = ran
                .as_ref()
                .map_or_else(|e| format!("failed: {e}"), |()| "succeeded".to_owned());
            crate::console::detail(&format!("l8s: {self} {ended}"));
            return ran;
        }
        self.execute(waiting)
    }

    fn execute(&self, waiting: Option<&Waiting>) -> Result<(), String> {
        let command_line = self.command();
        let (program, args) = match (self.root, command_line.split_first()) {
            (true, _) => ("sudo", command_line.as_slice()),
            (false, Some((program, args))) => (program.as_str(), args),
            (false, None) => return Ok(()),
        };
        let mut command = Command::new(program);
        // l8s's own standard output holds only what it prints for you to keep, such as a join token.
        command.args(args).stdout(std::io::stderr());
        // While a stage line shows, the output of a command not run as root goes to the log.
        if !self.root
            && crate::console::staged()
            && let (Some(out), Some(err)) = (crate::console::log_handle(), crate::console::log_handle())
        {
            command.stdout(out).stderr(err);
        }
        let checked = match (&self.stdin, self.stdin_sha256) {
            (Some(Input::File(path)), Some(sha256)) => Some(checked_read(path, sha256)?),
            (Some(Input::File(path)), None) => {
                let file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
                command.stdin(Stdio::from(file));
                None
            }
            (Some(Input::Bytes { bytes, .. }), _) => Some(bytes.clone()),
            (None, _) => None,
        };
        if checked.is_some() {
            command.stdin(Stdio::piped());
        }
        if let Some(path) = &self.log {
            let dir = path.parent().unwrap_or(Path::new("."));
            fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            let output = fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let errors = output.try_clone().map_err(|e| format!("{}: {e}", path.display()))?;
            command.stdout(output).stderr(errors);
        }
        let partial = match &self.stdout {
            Some(path) => {
                let (file, partial) = partial(path)?;
                command.stdout(Stdio::from(file));
                Some(partial)
            }
            None => None,
        };
        let spinning = waiting.filter(|w| w.spins() && self.log.is_none());
        // Off a stage line, a command not run as root passes its output through l8s, which shows it
        // and writes it to the log too.
        let teeing = !self.root && self.log.is_none() && !crate::console::staged();
        if spinning.is_some() || teeing {
            if self.stdout.is_none() {
                command.stdout(Stdio::piped());
            }
            command.stderr(Stdio::piped());
        }
        let mut passing = Vec::new();
        let ran = command
            .spawn()
            .map_err(|e| match e.kind() {
                ErrorKind::NotFound => format!("{program} isn't installed, or isn't on PATH"),
                _ => format!("{program}: {e}"),
            })
            .and_then(|mut child| {
                if spinning.is_some() || teeing {
                    passing.extend(child.stdout.take().map(|out| pass_on(out, spinning, true, teeing)));
                    passing.extend(child.stderr.take().map(|err| pass_on(err, spinning, false, teeing)));
                }
                if let (Some(bytes), Some(mut stdin)) = (&checked, child.stdin.take()) {
                    stdin.write_all(bytes).map_err(|e| format!("{program}: {e}"))?;
                }
                self.wait(&mut child, program, waiting)
            });
        for thread in passing {
            let _ = thread.join();
        }
        match (ran, &self.stdout, partial) {
            (Ok(status), Some(path), Some(partial)) if status.success() => {
                fs::rename(&partial, path).map_err(|e| format!("{}: {e}", path.display()))
            }
            (Ok(status), _, None) if status.success() => Ok(()),
            (ran, _, partial) => {
                if let Some(partial) = partial {
                    let _ = fs::remove_file(partial);
                }
                let failed = match ran {
                    Ok(status) => format!("{self} failed: {status}"),
                    Err(e) => e,
                };
                Err(match &self.log {
                    Some(path) => format!("{failed}; its output is in {}", path.display()),
                    None => failed,
                })
            }
        }
    }

    /// Waits for `child`, which runs `program`, and stops it past the deadline; meanwhile, the
    /// last line of the command's log, if it has one, says through `waiting` why it still waits.
    fn wait(&self, child: &mut Child, program: &str, waiting: Option<&Waiting>) -> Result<ExitStatus, String> {
        let Some((limit, stuck)) = self.deadline else {
            return child.wait().map_err(|e| format!("{program}: {e}"));
        };
        if self.root {
            let status = child.wait().map_err(|e| format!("{program}: {e}"))?;
            // timeout's own codes: 124 once it stopped the command, 137 once it killed it.
            return match status.code() {
                Some(124 | 137) => Err(format!("{program} didn't return within {}; {stuck}", spoken(limit))),
                _ => Ok(status),
            };
        }
        let started = Instant::now();
        let mut read = started;
        loop {
            if let Some(status) = child.try_wait().map_err(|e| format!("{program}: {e}"))? {
                return Ok(status);
            }
            if let (Some(waiting), Some(path)) = (waiting, &self.log)
                && read.elapsed() >= Duration::from_secs(1)
            {
                read = Instant::now();
                let log = fs::read(path).unwrap_or_default();
                let log = String::from_utf8_lossy(&log);
                if let Some(line) = log.lines().map(str::trim).rfind(|l| !l.is_empty()) {
                    waiting.update(line);
                }
            }
            if started.elapsed() >= limit {
                if child.kill().is_ok() {
                    let _ = child.wait();
                }
                return Err(format!("{program} didn't return within {}; {stuck}", spoken(limit)));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// A thread passing on each line `from` gives through `waiting`, if any, else to standard error,
/// and with `logged`, to the log too; `stdout` when `from` is the command's standard output.
fn pass_on(from: impl Read + Send + 'static, waiting: Option<&Waiting>, stdout: bool, logged: bool) -> JoinHandle<()> {
    let waiting = waiting.cloned();
    std::thread::spawn(move || {
        for line in BufReader::new(from).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches('\r');
            if logged {
                crate::console::log_only(line);
            }
            match &waiting {
                Some(waiting) => waiting.pass_on(line, stdout),
                // Straight to standard error, as the command's own would go.
                None => drop(writeln!(std::io::stderr(), "{line}")),
            }
        }
    })
}

/// The bytes of `path`, if their SHA-256 is `sha256`.
/// Removes each of `paths`, a file or a directory, unless it's gone already.
fn remove(paths: &[PathBuf]) -> Result<(), String> {
    for path in paths {
        let removed = if path.is_dir() {
            fs::remove_dir_all(path)
        } else {
            fs::remove_file(path)
        };
        if let Err(e) = removed
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(format!("removing {}: {e}", path.display()));
        }
    }
    Ok(())
}

pub fn checked_read(path: &Path, sha256: &str) -> Result<Vec<u8>, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let got = hex::encode(digest(&SHA256, &bytes));
    if got != sha256 {
        return Err(format!("{} has SHA-256 {got}, not the pinned {sha256}", path.display()));
    }
    Ok(bytes)
}

/// The release's own values, as helm get values gives them, or none before its first install.
fn release_values(settings: &Settings) -> Result<Option<Value>, String> {
    let release = &settings.release;
    match helm_output(settings, &["get", "values", release, "-o", "json"]) {
        Ok(values) => serde_json::from_str(&values).map_err(|e| format!("helm get values {release}: {e}")),
        Err(e) if e.contains("release: not found") => Ok(None),
        Err(e) => Err(e),
    }
}

/// The values that give Lemonade `devices` `wanted`, with each other device of `release`, the
/// release's own values, at 0, in its devices, and each device in its resources' limits and
/// requests at its count in `wanted`, else 0, since Helm merges a map it's given over the
/// release's and Kubernetes holds a device's request equal to its limit.
fn device_values(wanted: &Value, release: Option<&Value>) -> Value {
    let given = |path: &str| {
        release
            .and_then(|values| values.pointer(path))
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(serde_json::Map::keys)
            .cloned()
            .collect::<Vec<_>>()
    };
    let mut devices = wanted.as_object().cloned().unwrap_or_default();
    for name in given("/devices") {
        devices.entry(name).or_insert(json!(0));
    }
    let mut resources = serde_json::Map::new();
    for kind in ["limits", "requests"] {
        let counted: serde_json::Map<String, Value> = given(&format!("/resources/{kind}"))
            .into_iter()
            .filter(|name| {
                !["cpu", "memory", "ephemeral-storage"].contains(&name.as_str()) && !name.starts_with("hugepages-")
            })
            .map(|name| {
                let count = wanted.get(&name).cloned().unwrap_or(json!(0));
                (name, count)
            })
            .collect();
        if !counted.is_empty() {
            resources.insert(kind.to_owned(), Value::Object(counted));
        }
    }
    if resources.is_empty() {
        json!({"devices": devices})
    } else {
        json!({"devices": devices, "resources": resources})
    }
}

/// Writes `bytes` to `path` in a new file only you may read, which takes its place only once
/// it's whole.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let (mut file, partial) = partial(path)?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&partial, path));
    written.map_err(|e| {
        let _ = fs::remove_file(&partial);
        format!("{}: {e}", path.display())
    })
}

/// A new file beside `path`, only you may read, to take its place once it's whole.
fn partial(path: &Path) -> Result<(fs::File, PathBuf), String> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut made = fs::DirBuilder::new();
    made.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut made, 0o700);
    made.create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let name = path
        .file_name()
        .ok_or_else(|| format!("{} names no file", path.display()))?
        .to_string_lossy();
    let partial = dir.join(format!(".{name}.{}.partial", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let file = options
        .open(&partial)
        .map_err(|e| format!("{}: {e}", partial.display()))?;
    Ok((file, partial))
}

impl fmt::Display for Run {
    /// The command as an equivalent shell line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut line = self.command().iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ");
        if self.root {
            line = format!("sudo {line}");
        }
        match &self.stdin {
            Some(Input::File(path)) => write!(line, " < {}", quote(&path.display().to_string()))?,
            Some(Input::Bytes { shown, .. }) => write!(line, " < [{shown}]")?,
            None => {}
        }
        if let Some(path) = &self.log {
            write!(line, " > {} 2>&1", quote(&path.display().to_string()))?;
        }
        match &self.stdout {
            Some(path) => write!(f, "(umask 077; {line} > {})", quote(&path.display().to_string())),
            None => f.write_str(&line),
        }
    }
}

/// `text` as one shell word.
pub fn quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./=:,+@%".contains(&b));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// A step through the Kubernetes API, as you.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kube {
    WaitNode,
    /// Fetches and checks AMD's GPU device plugin's chart, then installs it, unless the cluster
    /// already runs that plugin.
    DevicePlugin(Box<DevicePlugin>),
    /// Creates or updates the namespace, enforcing the restricted Pod Security Standard.
    Namespace(String),
    /// Waits for the Deployment to roll out, if the release has it, as one without its gateway
    /// doesn't.
    Rollout {
        namespace: String,
        deployment: String,
    },
    /// The custom resource definitions in the file, applied server-side as Helm's, since Helm
    /// applies a chart's only on its first install; `chart` is their chart's metadata, as helm
    /// show chart prints it, and `namespace` the release's.
    Crds {
        path: PathBuf,
        chart: PathBuf,
        namespace: String,
    },
    /// Stops unless the cluster runs a Kubernetes that `kubeVersion` in the chart's metadata,
    /// as helm show chart prints it, takes.
    ChartKubernetes(PathBuf),
    /// Deletes each of the release's Tools in `namespace` whose fixed fields the upgrade's server
    /// dry run `rendered` would change, once every check before the upgrade has passed, so the
    /// upgrade creates it again; unless `status`, Helm's status of `release`, says another
    /// operation holds it.
    ReplaceTools {
        namespace: String,
        release: String,
        rendered: Box<Run>,
        status: Box<Run>,
    },
    /// Every Deployment of Lemonade the release has: one, or with several hosts, one per host.
    Lemonades {
        namespace: String,
        selector: String,
    },
    /// Labels the K3s server's Node so `ServiceLB` publishes the gateway's address there alone, as
    /// it does on one host, once other hosts join.
    EnableLb,
    /// Creates the registry's TLS Secret in `namespace`, unless it's there, with a certificate for
    /// `host` signed as it runs by the CA in `config`, so no plan holds the certificate's key.
    RegistryTls {
        config: PathBuf,
        host: String,
        namespace: String,
    },
    /// Sets a label on a Node, as a cluster admin.
    LabelNode {
        node: String,
        label: String,
        value: String,
        /// The UID the Node had when l8s chose it, if it did: a Node made again since, under its
        /// name, takes no label, and the step fails.
        uid: Option<String>,
    },
    /// Removes a label from a Node, as a cluster admin.
    UnlabelNode {
        node: String,
        label: String,
    },
    /// Sets, or with none removes, a Node's admission in a `ConfigMap`, creating it if it isn't there.
    Admit {
        namespace: String,
        config_map: String,
        node: String,
        admission: Option<Admission>,
    },
    /// Removes an annotation from a Node, as a cluster admin.
    UnannotateNode {
        node: String,
        annotation: String,
    },
    /// Waits for a `StatefulSet`'s pods to be ready.
    StatefulSetReady {
        namespace: String,
        name: String,
    },
    /// Scales a Deployment to none, and waits for its pods to go.
    ScaleToZero {
        namespace: String,
        deployment: String,
    },
    /// A Secret in `namespace` whose key `url` holds the proxy's URL with its password, which the
    /// download and build Jobs read, so the password stays out of Helm's values.
    ProxySecret {
        namespace: String,
        name: String,
        url: Input,
    },
    /// Every engine's `ModelDeployment` the release has, Ready once its Lemonade has registered it,
    /// as the gateway sees it; none without the gateway.
    Engines {
        namespace: String,
        selector: String,
    },
    /// What `release` leaves in `namespace` once Helm uninstalls it, with `models`, its volume too.
    Leftovers {
        namespace: String,
        release: String,
        models: bool,
    },
    /// The gateway's certificate in `namespace`, and the custom resource definitions, with every
    /// User and key on the cluster.
    Keys {
        namespace: String,
        release: String,
    },
    /// The label that keeps K3s's load balancer on the server's Node, off that Node.
    ServiceLb,
}

/// A device plugin's chart, fetched to `archive`, checked against `sha256`, and installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevicePlugin {
    pub kind: DevicePluginKind,
    pub fetch: Run,
    pub archive: PathBuf,
    pub sha256: &'static str,
    pub install: Run,
}

impl fmt::Display for DevicePlugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unless a device plugin already offers {}: {}, then sha256 {} == {}, then {}",
            self.kind.resource(),
            self.fetch,
            self.archive.display(),
            self.sha256,
            self.install
        )
    }
}

impl fmt::Display for Kube {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kube::WaitNode => write!(f, "wait for a Node to be Ready, for at most {}", spoken(NODE_TIMEOUT)),
            Kube::DevicePlugin(plugin) => write!(f, "{plugin}"),
            Kube::ProxySecret { namespace, name, .. } => write!(
                f,
                "apply Secret {namespace}/{name}, holding the proxy's URL with its password, for the download and build Jobs"
            ),
            Kube::Namespace(name) => write!(
                f,
                "apply Namespace {name}, labeled pod-security.kubernetes.io/enforce=restricted"
            ),
            Kube::Rollout { namespace, deployment } => write!(
                f,
                "wait for Deployment {namespace}/{deployment} to roll out, if the release has it, for at most {}, unless its pod requests more memory than any Node it may run on has",
                spoken(ROLLOUT_TIMEOUT)
            ),
            Kube::RegistryTls {
                config,
                host,
                namespace,
            } => write!(
                f,
                "create Secret {namespace}/{}: zot's certificate for {host} and its Service, signed by the CA in {}, and that CA, unless it's there",
                crate::cluster::grow::REGISTRY_TLS,
                config.display()
            ),
            Kube::LabelNode { .. } | Kube::UnlabelNode { .. } | Kube::Admit { .. } | Kube::UnannotateNode { .. } => {
                self.fmt_node(f)
            }
            Kube::StatefulSetReady { namespace, name } => write!(
                f,
                "wait for StatefulSet {namespace}/{name}'s pods to be ready, for at most {}",
                spoken(NODE_TIMEOUT)
            ),
            Kube::ScaleToZero { namespace, deployment } => write!(
                f,
                "scale Deployment {namespace}/{deployment} to 0, and wait for its pods to go, for at most {}",
                spoken(NODE_TIMEOUT)
            ),
            Kube::EnableLb => write!(
                f,
                "label the K3s server's Node {ENABLE_LB}=true, so ServiceLB publishes the gateway's address there alone once other hosts join, waiting for it for at most {}",
                spoken(NODE_TIMEOUT)
            ),
            Kube::Lemonades { namespace, .. } => write!(
                f,
                "wait for each host's Lemonade Deployment in {namespace} to roll out, for at most {}, unless a pod requests more memory than any Node it may run on has",
                spoken(ROLLOUT_TIMEOUT)
            ),
            Kube::ChartKubernetes(chart) => write!(
                f,
                "stop unless the cluster runs a Kubernetes that the kubeVersion in {} takes",
                chart.display()
            ),
            Kube::ReplaceTools {
                namespace, rendered, ..
            } => write!(
                f,
                "delete each of the Tools in {namespace} whose server, capabilities, approvedFor, isolation, or tools {rendered} renders changed, since a Tool never changes them in place, unless Helm holds the release for another operation; the upgrade creates them again"
            ),
            Kube::Crds { path, .. } => write!(
                f,
                "apply the custom resource definitions in {} server-side, as field manager helm, taking their fields, except those a Helm release owns",
                path.display()
            ),
            Kube::Engines { namespace, .. } => write!(
                f,
                "wait for each of the release's engines' ModelDeployments in {namespace} to be Ready, if the release has the gateway, for at most {}",
                spoken(ROLLOUT_TIMEOUT)
            ),
            Kube::Leftovers {
                namespace,
                release,
                models,
            } => write!(
                f,
                "delete what {release} leaves in {namespace}, each if it's there: the hook Jobs and what they use; then, once its pods have ended, for at most 5 min, zot's volume{}, the NetworkPolicy {release}-metrics, and the copy of the policy on Lemonade's pods, and its binding, that the chart's hook made, {}; and once no Helm release is left in {namespace}, the Secrets l8s-registry-tls and l8s-proxy",
                if *models {
                    format!(", the models' volume, {release}-models")
                } else {
                    String::new()
                },
                pods_first(namespace, release)
            ),
            Kube::Keys { namespace, release } => write!(
                f,
                "delete the gateway's certificate, Secret {namespace}/{release}-gateway-tls or, with cert-manager, its CA, {release}-gateway-ca, and the custom resource definitions of l8s.lemonade-server.ai, with every User and key on the cluster"
            ),
            Kube::ServiceLb => write!(
                f,
                "remove the label svccontroller.k3s.cattle.io/enablelb=true from the server's Node, as the several-hosts playbook gives it"
            ),
        }
    }
}

impl Kube {
    /// Says what a step on a Node does: label it, admit it, or remove a label or annotation.
    fn fmt_node(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kube::LabelNode {
                node,
                label,
                value,
                uid,
            } => match uid {
                Some(uid) => write!(f, "label Node {node} {label}={value}, while its UID is {uid}"),
                None => write!(f, "label Node {node} {label}={value}"),
            },
            Kube::UnlabelNode { node, label } => write!(f, "remove Node {node}'s label {label}"),
            Kube::Admit {
                namespace,
                config_map,
                node,
                admission,
            } => match admission {
                Some(Admission { join_id, uid }) => write!(
                    f,
                    "admit Node {node}, UID {uid}, joined with ID {join_id}, in ConfigMap {namespace}/{config_map}"
                ),
                None => write!(f, "admit Node {node} no longer, in ConfigMap {namespace}/{config_map}"),
            },
            Kube::UnannotateNode { node, annotation } => {
                write!(f, "remove Node {node}'s annotation {annotation}")
            }
            _ => Ok(()),
        }
    }
}

fn spoken(duration: Duration) -> String {
    match duration.as_secs() {
        seconds if seconds % 60 == 0 => format!("{} min", seconds / 60),
        seconds => format!("{seconds} s"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Run(Run),
    Helm(Run),
    /// The `helm upgrade` of an existing release with values files, which the removal check reruns
    /// as a dry run.
    HelmUpgrade(Run),
    /// Stops unless the file at `path`, which the next step reads, has SHA-256 `sha256`.
    Check {
        path: PathBuf,
        sha256: &'static str,
    },
    Write {
        path: PathBuf,
        file: Box<File>,
    },
    /// Writes `text` to `path`, a file only you may read, which the plan prints as `shown`.
    Private {
        path: PathBuf,
        text: String,
        shown: String,
    },
    /// Writes the values file at `path` that gives engines on the CPU `CPU_ENGINE_PARALLEL` slots,
    /// unless the release's own values set `engineParallel`, which Helm then keeps.
    CpuSlots(PathBuf),
    /// Writes the values file at `path` that gives Lemonade `devices`, with each other device the
    /// release's devices and resources give at 0, since Helm merges a map over the release's.
    Devices {
        path: PathBuf,
        devices: Value,
    },
    Kube(Kube),
    /// Begins a stage of the plan, which the terminal shows as one line; the plan doesn't print
    /// it.
    Stage(crate::console::Stage),
    /// Stops unless Rancher Desktop already runs, or will start, at the settings l8s starts it with.
    RancherDesktop,
    /// Makes the registry's CA in the directory, unless it's there; its key stays there, off the
    /// cluster.
    RegistryCa(PathBuf),
    /// Writes the bytes to a file of yours, making its directory, on every OS.
    Save {
        path: PathBuf,
        input: Input,
    },
    /// Says which of the release's models and engines the upgrade removes, as `--allow-removal`
    /// lets it.
    Removes(Removals),
    /// Says what the next Helm upgrade downloads, and stops unless it fits.
    Fits(Box<Fits>),
    /// Stops if Helm holds the release pending, from an install, upgrade, or rollback that
    /// stopped partway, which Helm then refuses to change; through the kubeconfig given, as the
    /// K3s already here's copy before K3s's installer restarts it, else the install's.
    Release(Option<PathBuf>),
    /// Stops unless the K3s here, as its kubeconfig's copy reaches it, runs its pods and Services
    /// on `K3S_NETWORKS`'s, since its installer would move them, which K3s can't do to a running
    /// cluster.
    K3sNetworks(PathBuf),
    /// Root sets the kernel's settings back to what they were before l8s install or join changed
    /// them, unless a kubelet still runs.
    Kernel,
    /// Root deletes the ufw rules l8s join added.
    JoinFirewall,
    /// Removes files and directories of l8s's own, each if it's there.
    Remove(Vec<PathBuf>),
    /// Stops `--no-gpu-isolation` while a Lemonade pod, of any release, runs on this host's Node, as
    /// `install::no_lemonade_here` says, through a copy of K3s's kubeconfig at the path, which it
    /// deletes.
    NoLemonadeHere(PathBuf),
    /// Once the release is gone and K3s stays, root turns this host's GPU isolation off, as
    /// `gpu::isolation_left` does.
    GpuIsolationLeft,
}

impl Step {
    /// Whether this is Helm's install or upgrade of `release`, which waits on the chart's hooks,
    /// such as the model download, so l8s narrates its pods meanwhile.
    pub fn upgrades(&self, release: &str) -> bool {
        match self {
            Step::HelmUpgrade(_) => true,
            Step::Helm(run) => run.argv.get(1).is_some_and(|a| a == "upgrade") && run.argv.iter().any(|a| a == release),
            _ => false,
        }
    }

    /// The line the log, or the terminal with `--verbose`, gives this step as it runs, which, as
    /// the plan's own, holds no secret: a file's contents show as what they're for.
    pub fn logged(&self) -> String {
        format!("l8s: [{}] {self}", self.tag())
    }

    fn tag(&self) -> &'static str {
        match self {
            Step::Run(run) if run.root => "sudo",
            Step::Kernel | Step::JoinFirewall | Step::GpuIsolationLeft => "sudo",
            Step::Run(_) => "you",
            Step::Helm(_) | Step::HelmUpgrade(_) | Step::Kube(Kube::DevicePlugin(_)) => "helm",
            Step::Check { .. }
            | Step::RancherDesktop
            | Step::Removes(_)
            | Step::NoLemonadeHere(_)
            | Step::Fits(_)
            | Step::Release(_)
            | Step::K3sNetworks(_) => "check",
            Step::Write { .. }
            | Step::Remove(_)
            | Step::RegistryCa(_)
            | Step::Save { .. }
            | Step::Private { .. }
            | Step::CpuSlots(_)
            | Step::Devices { .. } => "write",
            Step::Kube(_) => "kube",
            Step::Stage(_) => "stage",
        }
    }
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::Stage(stage) => write!(f, "{}", stage.doing),
            Step::Run(run) | Step::Helm(run) | Step::HelmUpgrade(run) => match run.deadline {
                Some((limit, _)) => write!(f, "{run}, stopped after {}", spoken(limit)),
                None => write!(f, "{run}"),
            },
            Step::Check { path, sha256 } => write!(f, "sha256 {} == {sha256}", path.display()),
            Step::Save { path, input } => match input {
                Input::Bytes { shown, .. } => write!(f, "{}: {shown}", path.display()),
                Input::File(from) => write!(f, "{}: {}'s bytes", path.display(), from.display()),
            },
            Step::Write { path, file } => write!(
                f,
                "{}: {}",
                path.display(),
                serde_json::to_string(file).map_err(|_| fmt::Error)?
            ),
            Step::Private { path, shown, .. } => write!(f, "{}: {shown}", path.display()),
            Step::CpuSlots(path) => write!(
                f,
                "{}: {{\"engineParallel\":{CPU_ENGINE_PARALLEL}}}, unless the release's own values set engineParallel, which it keeps",
                path.display()
            ),
            Step::Devices { path, devices } => write!(
                f,
                "{}: devices {devices}, and 0 for each other device the release's devices and resources give",
                path.display()
            ),
            Step::Kube(kube) => write!(f, "{kube}"),
            Step::Fits(fits) => write!(f, "{fits}"),
            Step::RancherDesktop => write!(
                f,
                "stop unless Rancher Desktop, as rdctl list-settings or its settings.json says, runs {RANCHER_DESKTOP_ENGINE} with Kubernetes off or at {RANCHER_DESKTOP_KUBERNETES}"
            ),
            Step::Release(None) => write!(
                f,
                "stop if Helm holds the release pending, from an install, upgrade, or rollback that stopped partway"
            ),
            Step::Release(Some(kubeconfig)) => write!(
                f,
                "stop if Helm, through {}, which this step then deletes, holds the release pending, from an install, upgrade, or rollback that stopped partway",
                kubeconfig.display()
            ),
            Step::K3sNetworks(kubeconfig) => write!(
                f,
                "stop unless the K3s here, as K3s says through {}, runs its pods and Services on {} and {}",
                kubeconfig.display(),
                crate::host::k3s::k3s_network("--cluster-cidr"),
                crate::host::k3s::k3s_network("--service-cidr")
            ),
            Step::RegistryCa(dir) => write!(
                f,
                "{}: the registry's CA, unless it's there, with its key readable by you alone and never on the cluster",
                dir.join(crate::host::registry::CA_CERT).display()
            ),
            Step::Removes(removals) => write!(f, "the upgrade removes {removals}, as --allow-removal allows"),
            Step::Remove(paths) => write!(
                f,
                "remove {}",
                paths
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Step::Kernel => write!(
                f,
                "if l8s's record {KERNEL_BEFORE} is here, and no kubelet, K3s, or RKE2 runs here: sudo rm -f {KUBELET_SYSCTLS_FILE}, sudo sysctl -p the record, then sudo rm -f the record"
            ),
            Step::JoinFirewall => write!(
                f,
                "sudo ufw --force delete each rule sudo ufw status numbered lists with a comment l8s join gives its rules, if ufw is here"
            ),
            Step::NoLemonadeHere(kubeconfig) => write!(
                f,
                "stop if a Lemonade pod, of any release, runs on this host's Node, as K3s says through {}, which this step then deletes, or K3s can't say, since Lemonade checks GPU isolation only as it starts",
                kubeconfig.display()
            ),
            Step::GpuIsolationLeft => write!(
                f,
                "if l8s wrote {GPU_ISOLATION_RULE}, and no Lemonade pod, of any release, runs on this host's Node, as the cluster says: sudo tee each GPU's enforce_isolation < [0 for each partition], then sudo rm -f {GPU_ISOLATION_RULE}"
            ),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan(pub Vec<Step>);

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Steps that need root (each runs through sudo):")?;
        let mut root = self
            .0
            .iter()
            .filter(|s| {
                matches!(s, Step::Run(run) if run.root)
                    || matches!(s, Step::Kernel | Step::JoinFirewall | Step::GpuIsolationLeft)
            })
            .peekable();
        if root.peek().is_none() {
            writeln!(f, "  none")?;
        }
        for step in root {
            writeln!(f, "  {step}")?;
        }
        writeln!(f, "\nPlan:")?;
        if let Some(helm) = self.helm().filter(|helm| pinned(helm)) {
            writeln!(
                f,
                "  [you]   Helm {HELM_VERSION} at {}, unless it's there: from get.helm.sh, checked by SHA-256",
                helm.display()
            )?;
        }
        for step in self.0.iter().filter(|step| !matches!(step, Step::Stage(_))) {
            if let Step::Run(run) | Step::Helm(run) | Step::HelmUpgrade(run) = step
                && let (Some(Input::File(path)), Some(sha256)) = (&run.stdin, run.stdin_sha256)
            {
                writeln!(
                    f,
                    "  [check] sha256 {} == {sha256}, then the next step reads the bytes checked",
                    path.display()
                )?;
            }
            writeln!(f, "  {:<8}{step}", format!("[{}]", step.tag()))?;
        }
        Ok(())
    }
}

impl Plan {
    /// The Helm the plan's first Helm step runs, which the plan checks before any step.
    fn helm(&self) -> Option<&Path> {
        self.0.iter().find_map(|step| match step {
            Step::Helm(run) | Step::HelmUpgrade(run) => run.argv.first().map(Path::new),
            _ => None,
        })
    }

    /// The plan's upgrade of an existing release with values files, if it has exactly one.
    pub fn upgrade(&self) -> Option<&Run> {
        let mut upgrades = self.0.iter().filter_map(|step| match step {
            Step::HelmUpgrade(run) => Some(run),
            _ => None,
        });
        let upgrade = upgrades.next()?;
        upgrades.next().is_none().then_some(upgrade)
    }

    /// Runs each step in turn, saying which on standard error, and stops at the first that fails.
    pub async fn run(&self, settings: &Settings) -> Result<(), String> {
        if let Some(helm) = self.helm() {
            fetch_helm(helm)?;
        }
        let mut client: Option<Client> = None;
        // Steps before the plan's first stage show as part of it.
        if let Some(Step::Stage(first)) = self.0.iter().find(|step| matches!(step, Step::Stage(_))) {
            crate::console::begin(first.clone());
        }
        for step in &self.0 {
            if let Step::Stage(stage) = step {
                crate::console::begin(stage.clone());
                continue;
            }
            crate::console::detail(&step.logged());
            match step {
                Step::Helm(run) | Step::HelmUpgrade(run) if step.upgrades(&settings.release) => {
                    // An upgrade with --rollback-on-failure, whose rollback Helm may not finish, goes
                    // back to the revision serving before it.
                    let before = matches!(step, Step::HelmUpgrade(_))
                        .then(|| serving(&history(settings)))
                        .flatten();
                    if let Err(failed) = helm_upgrade(run, settings, client.clone()).await {
                        let again = match (before, &client) {
                            (Some(revision), Some(client)) => roll_back_again(client.clone(), settings, revision)
                                .await
                                .unwrap_or_else(|e| format!("\n{e}")),
                            _ => String::new(),
                        };
                        return Err(format!("{failed}{again}"));
                    }
                }
                // K3s's install script, which root reads checked, and which can run for minutes.
                Step::Run(run) if run.root && run.stdin_sha256.is_some() => {
                    let waiting = Waiting::after_output("waiting for K3s's install script");
                    run.run(Some(&waiting))?;
                    waiting.done("K3s's install script finished");
                }
                Step::Run(run) if !run.root && run.deadline.is_some() => {
                    let command = run.argv.iter().take(2).cloned().collect::<Vec<_>>();
                    let waiting = Waiting::start(format!("waiting for {}", command.join(" ")));
                    run.run(Some(&waiting))?;
                    waiting.done(&format!("{} returned", command.join(" ")));
                }
                Step::Run(run) | Step::Helm(run) | Step::HelmUpgrade(run) => run.run(None)?,
                Step::Check { path, sha256 } => drop(checked_read(path, sha256)?),
                Step::Write { path, file } => file.write(path)?,
                Step::Save { path, input } => save(path, input)?,
                Step::RegistryCa(dir) => crate::host::registry::make_ca(dir)?,
                Step::Private { path, text, .. } => write_private(path, text.as_bytes())?,
                Step::Devices { path, devices } => {
                    let text = device_values(devices, release_values(settings)?.as_ref());
                    write_private(path, text.to_string().as_bytes())?;
                }
                Step::CpuSlots(path) => {
                    let text = if release_values(settings)?
                        .and_then(|values| values.get("engineParallel").cloned())
                        .is_some()
                    {
                        json!({})
                    } else {
                        json!({"engineParallel": CPU_ENGINE_PARALLEL})
                    };
                    write_private(path, text.to_string().as_bytes())?;
                }
                Step::RancherDesktop => {
                    check_rancher_desktop(rancher_desktop_settings("rdctl")?.as_ref())?;
                }
                Step::Removes(_) | Step::Stage(_) => {}
                Step::Fits(fits) => {
                    if client.is_none() {
                        client = Some(settings.client(false).await?);
                    }
                    fits.check(client.clone().ok_or("no client")?, settings).await?;
                }
                Step::Release(here) => check_release(settings, here.as_deref())?,
                Step::K3sNetworks(kubeconfig) => {
                    crate::host::k3s::check_networks(settings, kubeconfig).await?;
                }
                Step::Kernel => restore_kernel()?,
                Step::JoinFirewall => delete_join_firewall_rules()?,
                Step::Remove(paths) => remove(paths)?,
                Step::Kube(kube) => {
                    if client.is_none() {
                        client = Some(settings.client(false).await?);
                    }
                    kube.run(client.clone().ok_or("no client")?).await?;
                }
                Step::NoLemonadeHere(kubeconfig) => {
                    crate::host::gpu::no_lemonade_in_k3s_here(settings, kubeconfig).await?;
                }
                Step::GpuIsolationLeft => {
                    if client.is_none() {
                        client = Some(settings.client(false).await?);
                    }
                    crate::host::gpu::isolation_left(client.as_ref().ok_or("no client")?).await?;
                }
            }
        }
        crate::console::finish();
        Ok(())
    }
}

/// Sets `node`'s join ID in `ConfigMap` `name` in `namespace`, or with none, removes it, creating
/// the `ConfigMap` if it isn't there.
async fn admit(
    client: Client,
    namespace: &str,
    name: &str,
    node: &str,
    admission: Option<&Admission>,
) -> Result<(), String> {
    let api: Api<ConfigMap> = Api::namespaced(client, namespace);
    let failed = |e: kube::Error| format!("writing ConfigMap {namespace}/{name}: {e}");
    if api.get_opt(name).await.map_err(failed)?.is_none() {
        let created = ConfigMap {
            metadata: ObjectMeta {
                name: Some(name.to_owned()),
                ..ObjectMeta::default()
            },
            ..ConfigMap::default()
        };
        match api.create(&kube::api::PostParams::default(), &created).await {
            Ok(_) => {}
            Err(kube::Error::Api(status)) if status.code == 409 => {}
            Err(e) => return Err(failed(e)),
        }
    }
    let value = admission
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| e.to_string())?;
    let patch = json!({"data": {node: value}});
    api.patch(name, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .map(drop)
        .map_err(failed)
}

/// Writes `input`'s bytes to `path`, making its directory.
fn save(path: &Path, input: &Input) -> Result<(), String> {
    let bytes = match input {
        Input::Bytes { bytes, .. } => bytes.clone(),
        Input::File(from) => fs::read(from).map_err(|e| format!("{}: {e}", from.display()))?,
    };
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Runs `run`, Helm's upgrade of the release `settings` name, which waits on the chart's hooks,
/// such as the model download, while `client`, if l8s has one yet, reads what the release's pods
/// do.
async fn helm_upgrade(run: &Run, settings: &Settings, client: Option<Client>) -> Result<(), String> {
    let waiting = Waiting::start(format!("waiting for Helm to upgrade release {}", settings.release));
    let ended = match &client {
        Some(client) => progress::ended_pods(client, &settings.namespace, &settings.release).await,
        None => BTreeSet::new(),
    };
    let failure = Arc::new(Mutex::new(None));
    let narrating = client.map(|client| {
        let (namespace, release) = (settings.namespace.clone(), settings.release.clone());
        let (waiting, narrator, ended) = (waiting.clone(), client.clone(), ended.clone());
        let failures = tokio::spawn(status::download_failures(
            client.clone(),
            settings.clone(),
            ended.clone(),
            failure.clone(),
        ));
        let task = tokio::spawn(async move {
            loop {
                if let Some(state) = progress::release_state(&narrator, &namespace, &release, &ended).await {
                    waiting.update(&state);
                }
                tokio::time::sleep(progress::POLL).await;
            }
        });
        (task, failures, client)
    });
    let helm = {
        let (run, waiting) = (run.clone(), waiting.clone());
        tokio::task::spawn_blocking(move || run.run(Some(&waiting)))
    };
    let ran = helm.await.map_err(|e| e.to_string()).and_then(|ran| ran);
    if let Some((narrating, failures, client)) = narrating {
        narrating.abort();
        failures.abort();
        // A hook that failed as Helm returned says why in its log's last lines.
        if ran.is_err()
            && let Some(state) = progress::release_state(&client, &settings.namespace, &settings.release, &ended).await
        {
            waiting.update(&state);
        }
    }
    ran.map(|()| waiting.done(&format!("Helm upgraded release {}", settings.release)))
        .map_err(|e| {
            let failure = progress::lock(&failure).take();
            let failure = failure.map_or_else(String::new, |lines| format!("\nThe download Job failed:\n{lines}"));
            format!("{e}{}{failure}", last_seen(&waiting))
        })
}

/// Where a wait that failed stood, as the cluster last said.
fn last_seen(waiting: &Waiting) -> String {
    waiting
        .seen()
        .map_or_else(String::new, |seen| format!("; when l8s last looked, {seen}"))
}

/// Applies Namespace `name`, enforcing the restricted Pod Security Standard.
async fn apply_namespace(client: Client, name: &str) -> Result<(), String> {
    let namespace = Namespace {
        metadata: ObjectMeta {
            name: Some(name.to_owned()),
            labels: Some([(PSA_ENFORCE.to_owned(), "restricted".to_owned())].into()),
            ..ObjectMeta::default()
        },
        ..Namespace::default()
    };
    let api = Api::<Namespace>::all(client);
    match api
        .patch(name, &PatchParams::apply(FIELD_MANAGER), &Patch::Apply(&namespace))
        .await
    {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(status)) if status.is_conflict() => {
            let level = api
                .get_opt(name)
                .await
                .ok()
                .flatten()
                .and_then(|namespace| namespace.metadata.labels)
                .and_then(|labels| labels.get(PSA_ENFORCE).cloned())
                .unwrap_or_default();
            Err(format!(
                "Namespace {name} has {PSA_ENFORCE}={level}, which another tool set, and Lemonnetes runs its pods only under restricted, so l8s changed nothing there: if the namespace's other pods run under restricted too, set it with kubectl label namespace {name} {PSA_ENFORCE}=restricted --overwrite and run l8s install again; otherwise install in a namespace of its own, with --namespace"
            ))
        }
        Err(e) => Err(format!("applying Namespace {name}: {e}")),
    }
}

/// Runs `install` unless the cluster already runs the plugin; refuses to upgrade a release of its
/// name that l8s didn't install.
async fn device_plugin(client: Client, plugin: &DevicePlugin) -> Result<(), String> {
    let kind = plugin.kind;
    // What l8s can't read could be a plugin running, so it stops rather than install a second.
    let unread = |what: &str, e: kube::Error| {
        format!(
            "l8s can't tell whether {} already runs, as listing {what} failed, so it installs none: {e}",
            kind.named()
        )
    };
    let nodes = Api::<Node>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| unread("Nodes", e))?
        .items;
    let daemon_sets = Api::<DaemonSet>::all(client.clone())
        .list(&ListParams::default())
        .await
        .map_err(|e| unread("DaemonSets", e))?
        .items;
    // Helm labels the Secret that records each revision with its upgrade's labels.
    let revisions = Api::<Secret>::namespaced(client, "kube-system")
        .list(&ListParams::default().labels(&format!("owner=helm,name={}", kind.release())))
        .await
        .map(|list| list.items)
        .map_err(|e| unread("Helm's releases in kube-system", e));
    if let Some(found) = kind.runs(&nodes, &daemon_sets, revisions.as_deref())? {
        crate::console::note(&format!(
            "l8s: {found} already runs {}, so l8s installs none of its own and leaves that one as it is",
            kind.named()
        ));
        return Ok(());
    }
    plugin.fetch.run(None)?;
    drop(checked_read(&plugin.archive, plugin.sha256)?);
    plugin.install.run(None)
}

/// Applies the Secret `name` in `namespace`, with `url`, the proxy's, under its key `url`.
async fn apply_proxy_secret(client: Client, namespace: &str, name: &str, url: &Input) -> Result<(), String> {
    let Input::Bytes { bytes, .. } = url else {
        return Err("the proxy's Secret takes the URL l8s holds, not a file".to_owned());
    };
    let secret = Secret {
        metadata: ObjectMeta {
            name: Some(name.to_owned()),
            ..ObjectMeta::default()
        },
        data: Some([("url".to_owned(), ByteString(bytes.clone()))].into()),
        ..Secret::default()
    };
    Api::<Secret>::namespaced(client, namespace)
        .patch(name, &PatchParams::apply(FIELD_MANAGER).force(), &Patch::Apply(&secret))
        .await
        .map(drop)
        .map_err(|e| format!("applying Secret {namespace}/{name}: {e}"))
}

impl Kube {
    /// Runs a `LabelNode` or `UnlabelNode` step.
    async fn label(&self, client: Client) -> Result<(), String> {
        match self {
            Kube::LabelNode {
                node,
                label,
                value,
                uid,
            } => label_node(client, node, label, json!(value), uid.as_deref()).await,
            Kube::UnlabelNode { node, label } => label_node(client, node, label, Value::Null, None).await,
            _ => Ok(()),
        }
    }

    async fn run(&self, client: Client) -> Result<(), String> {
        match self {
            Kube::WaitNode => wait_node(client).await,
            Kube::Namespace(name) => apply_namespace(client, name).await,
            Kube::ProxySecret { namespace, name, url } => apply_proxy_secret(client, namespace, name, url).await,
            Kube::Rollout { namespace, deployment } => {
                let api: Api<Deployment> = Api::namespaced(client.clone(), namespace);
                match api.get_opt(deployment).await.map(|d| d.is_some()) {
                    Ok(false) => Ok(()),
                    Ok(true) => {
                        let waiting =
                            Waiting::start(format!("waiting for Deployment {namespace}/{deployment} to roll out"));
                        rollout(client, namespace, std::slice::from_ref(deployment), &waiting).await?;
                        waiting.done(&format!("Deployment {namespace}/{deployment} rolled out"));
                        Ok(())
                    }
                    Err(e) => Err(format!("reading Deployment {deployment}: {e}")),
                }
            }
            Kube::DevicePlugin(plugin) => device_plugin(client, plugin).await,
            Kube::ChartKubernetes(chart) => ChartVersion::read(chart)?.takes(
                &client
                    .apiserver_version()
                    .await
                    .map_err(|e| format!("reading the cluster's version: {e}"))?,
            ),
            Kube::ReplaceTools {
                namespace,
                release,
                rendered,
                status,
            } => replace_tools(client, namespace, (release, status), rendered).await,
            Kube::Crds { path, chart, namespace } => apply_definitions(client, path, chart, namespace).await,
            Kube::Leftovers {
                namespace,
                release,
                models,
            } => delete_leftovers(client, namespace, release, *models).await,
            Kube::Keys { namespace, release } => delete_keys(client, namespace, release).await,
            Kube::ServiceLb => delete_service_lb_label(client).await,
            Kube::Lemonades { namespace, selector } => lemonades(client, namespace, selector).await,
            Kube::EnableLb => enable_lb(client).await,
            Kube::RegistryTls {
                config,
                host,
                namespace,
            } => create(client, &crate::cluster::grow::tls_secret(config, host, namespace)?).await,
            Kube::LabelNode { .. } | Kube::UnlabelNode { .. } => self.label(client).await,
            Kube::Admit {
                namespace,
                config_map,
                node,
                admission,
            } => admit(client, namespace, config_map, node, admission.as_ref()).await,
            Kube::UnannotateNode { node, annotation } => unannotate_node(client, node, annotation).await,
            Kube::ScaleToZero { namespace, deployment } => scale_to_zero(client, namespace, deployment).await,
            Kube::StatefulSetReady { namespace, name } => stateful_set_ready(client, namespace, name).await,
            Kube::Engines { namespace, selector } => {
                let waiting = Waiting::start(format!("waiting for the release's engines in {namespace} to be Ready"));
                engines_ready(client, namespace, selector, &waiting).await?;
                waiting.done(&format!("the release's engines in {namespace} are Ready"));
                Ok(())
            }
        }
    }
}

/// Waits for each of Lemonade's Deployments in `namespace`, by `selector`, to roll out.
async fn lemonades(client: Client, namespace: &str, selector: &str) -> Result<(), String> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), namespace);
    let names: Vec<String> = api
        .list(&ListParams::default().labels(selector))
        .await
        .map_err(|e| format!("listing Lemonade's Deployments: {e}"))?
        .items
        .into_iter()
        .filter_map(|d| d.metadata.name)
        .collect();
    if names.is_empty() {
        return Err(format!("{namespace} has no Deployment of Lemonade"));
    }
    let waiting = Waiting::start(format!("waiting for Lemonade in {namespace} to roll out"));
    rollout(client, namespace, &names, &waiting).await?;
    waiting.done(&format!("Lemonade in {namespace} rolled out"));
    Ok(())
}

/// Creates the object `manifest` holds, unless one of its name is there.
async fn create(client: Client, manifest: &[u8]) -> Result<(), String> {
    let object: kube::api::DynamicObject = serde_json::from_slice(manifest).map_err(|e| e.to_string())?;
    let types = object.types.clone().ok_or("the manifest has no kind")?;
    let (group, version) = types
        .api_version
        .split_once('/')
        .unwrap_or(("", types.api_version.as_str()));
    let resource = kube::api::ApiResource::from_gvk(&kube::api::GroupVersionKind::gvk(group, version, &types.kind));
    let name = object.metadata.name.clone().unwrap_or_default();
    let namespace = object.metadata.namespace.clone().unwrap_or_default();
    let api: Api<kube::api::DynamicObject> = Api::namespaced_with(client, &namespace, &resource);
    match api.create(&kube::api::PostParams::default(), &object).await {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(status)) if status.code == 409 => Ok(()),
        Err(e) => Err(format!("creating {} {namespace}/{name}: {e}", types.kind)),
    }
}

/// Waits up to `NODE_TIMEOUT` for `StatefulSet` `name` in `namespace` to have every pod ready.
async fn stateful_set_ready(client: Client, namespace: &str, name: &str) -> Result<(), String> {
    let sets: Api<StatefulSet> = Api::namespaced(client, namespace);
    let ready = async {
        loop {
            if let Ok(set) = sets.get(name).await {
                let wanted = set.spec.replicas.unwrap_or(1);
                let ready = set.status.as_ref().and_then(|s| s.ready_replicas).unwrap_or(0);
                if ready >= wanted {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    };
    tokio::time::timeout(NODE_TIMEOUT, ready)
        .await
        .map_err(|_| format!("StatefulSet {name} wasn't ready after {}", spoken(NODE_TIMEOUT)))
}

/// Scales Deployment `deployment` in `namespace` to none, and waits up to `NODE_TIMEOUT` for its
/// pods to go, so another pod can take the devices they held.
async fn scale_to_zero(client: Client, namespace: &str, deployment: &str) -> Result<(), String> {
    let deployments: Api<Deployment> = Api::namespaced(client.clone(), namespace);
    let scaled = deployments
        .patch(
            deployment,
            &PatchParams::default(),
            &Patch::Merge(&serde_json::json!({"spec": {"replicas": 0}})),
        )
        .await
        .map_err(|e| format!("scaling Deployment {deployment} to 0: {e}"))?;
    let selector = scaled
        .spec
        .selector
        .match_labels
        .unwrap_or_default()
        .into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join(",");
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    let gone = async {
        loop {
            if let Ok(listed) = pods.list(&ListParams::default().labels(&selector)).await
                && listed.items.is_empty()
            {
                return;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    };
    tokio::time::timeout(NODE_TIMEOUT, gone).await.map_err(|_| {
        format!(
            "Deployment {deployment}'s pods were still there after {}",
            spoken(NODE_TIMEOUT)
        )
    })
}

/// Labels each K3s server Node `ENABLE_LB`, waiting for one for at most `NODE_TIMEOUT`.
async fn enable_lb(client: Client) -> Result<(), String> {
    let nodes: Api<Node> = Api::all(client);
    let servers = ListParams::default().labels("node-role.kubernetes.io/control-plane");
    let found = async {
        loop {
            if let Ok(listed) = nodes.list(&servers).await
                && !listed.items.is_empty()
            {
                return listed.items;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    };
    let servers = tokio::time::timeout(NODE_TIMEOUT, found)
        .await
        .map_err(|_| format!("no K3s server Node after {}", spoken(NODE_TIMEOUT)))?;
    for name in servers.into_iter().filter_map(|node| node.metadata.name) {
        label_node(nodes.clone().into_client(), &name, ENABLE_LB, json!("true"), None).await?;
    }
    Ok(())
}

/// Removes `annotation` from Node `node`.
async fn unannotate_node(client: Client, node: &str, annotation: &str) -> Result<(), String> {
    let patch = json!({"metadata": {"annotations": {annotation: null}}});
    Api::<Node>::all(client)
        .patch(node, &PatchParams::default(), &Patch::Merge(&patch))
        .await
        .map(drop)
        .map_err(|e| format!("removing Node {node}'s annotation {annotation}: {e}"))
}

/// Sets `label` to `value` on Node `node`, or with null, removes it.
/// Sets, or with a null `value` removes, Node `node`'s `label`; with `uid`, only while the Node has
/// that UID, which the patch carries, so the API server refuses it for a Node made again.
async fn label_node(client: Client, node: &str, label: &str, value: Value, uid: Option<&str>) -> Result<(), String> {
    let mut metadata = serde_json::Map::new();
    metadata.insert("labels".to_owned(), json!({label: value}));
    if let Some(uid) = uid {
        metadata.insert("uid".to_owned(), json!(uid));
    }
    match Api::<Node>::all(client)
        .patch(
            node,
            &PatchParams::default(),
            &Patch::Merge(&json!({"metadata": metadata})),
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(kube::Error::Api(status)) if uid.is_some() && (status.code == 409 || status.code == 422) => Err(format!(
            "Node {node} isn't the one l8s chose, whose UID was {}: it was made again under that name, so l8s labels nothing; add it again with l8s node add or l8s node admit ({})",
            uid.unwrap_or_default(),
            status.message
        )),
        Err(e) => Err(format!("setting Node {node}'s label {label}: {e}")),
    }
}

/// The label that has K3s's `ServiceLB` publish a `LoadBalancer`'s address on those Nodes alone.
const ENABLE_LB: &str = "svccontroller.k3s.cattle.io/enablelb";

/// Waits for a Node to be Ready, for at most `NODE_TIMEOUT`, saying why the first isn't.
async fn wait_node(client: Client) -> Result<(), String> {
    let nodes: Api<Node> = Api::all(client);
    let waiting = Waiting::start("waiting for a Node to be Ready");
    let ready = async {
        loop {
            let state = match nodes.list(&ListParams::default()).await {
                Ok(listed) if listed.items.iter().any(is_ready) => return,
                Ok(listed) => listed.items.first().map_or_else(
                    || "no Node has registered yet".to_owned(),
                    |node| {
                        let name = node.metadata.name.as_deref().unwrap_or("a Node");
                        let ready = node
                            .status
                            .as_ref()
                            .and_then(|s| s.conditions.as_ref())
                            .and_then(|c| c.iter().find(|c| c.type_ == "Ready"));
                        match ready {
                            Some(c) => format!(
                                "{name} isn't Ready: {}",
                                c.message.as_deref().unwrap_or("no reason given")
                            ),
                            None => format!("{name} has no Ready condition yet"),
                        }
                    },
                ),
                Err(e) => format!("the API server didn't answer: {e}"),
            };
            waiting.update(&state);
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    };
    tokio::time::timeout(NODE_TIMEOUT, ready).await.map_or_else(
        |_| {
            Err(format!(
                "no Node was Ready after {}{}",
                spoken(NODE_TIMEOUT),
                last_seen(&waiting)
            ))
        },
        |()| {
            waiting.done("a Node is Ready");
            Ok(())
        },
    )
}

/// Waits for each of `deployments` in `namespace` to roll out, for at most `ROLLOUT_TIMEOUT` in
/// all, saying through `waiting` why a pod isn't ready, and stops sooner once the scheduler finds
/// no Node with the memory one of their pods requests.
async fn rollout(client: Client, namespace: &str, deployments: &[String], waiting: &Waiting) -> Result<(), String> {
    let api: Api<Deployment> = Api::namespaced(client.clone(), namespace);
    let all = async {
        for deployment in deployments {
            await_condition(api.clone(), deployment, |d: Option<&Deployment>| {
                d.is_some_and(is_rolled_out)
            })
            .await
            .map_err(|e| format!("watching Deployment {deployment}: {e}"))?;
        }
        Ok(())
    };
    let unschedulable = async {
        let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
        let nodes: Api<Node> = Api::all(client.clone());
        let mut shown = None;
        loop {
            tokio::time::sleep(progress::POLL).await;
            for deployment in deployments {
                let Some(labels) = api
                    .get_opt(deployment)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|d| d.spec.selector.match_labels)
                else {
                    continue;
                };
                let selector = labels
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(",");
                let Ok(listed) = pods.list(&ListParams::default().labels(&selector)).await else {
                    continue;
                };
                for pod in &listed.items {
                    if let Some(state) = progress::pod_state(&client, pod).await {
                        waiting.update(&state);
                        break;
                    }
                }
                let hosts = nodes
                    .list(&ListParams::default())
                    .await
                    .map_or_else(|_| Vec::new(), |l| l.items);
                match short_of_memory(&listed.items, &hosts) {
                    Some(ShortOfMemory::Never(reason)) => return Err(reason),
                    Some(ShortOfMemory::ForNow(reason)) if shown.as_ref() != Some(&reason) => {
                        waiting.note(&reason);
                        shown = Some(reason);
                    }
                    _ => {}
                }
            }
        }
    };
    Box::pin(tokio::time::timeout(ROLLOUT_TIMEOUT, async {
        tokio::select! {
            done = all => done,
            stuck = unschedulable => stuck,
        }
    }))
    .await
    .unwrap_or_else(|_| {
        Err(format!(
            "{} didn't roll out in {}{}; l8s status says why",
            deployments.join(", "),
            spoken(ROLLOUT_TIMEOUT),
            last_seen(waiting)
        ))
    })
}

/// Waits for every `ModelDeployment` in `namespace` that `selector` picks to be Ready, for at most
/// `ROLLOUT_TIMEOUT`, saying through `waiting` which it waits for and why.
async fn engines_ready(client: Client, namespace: &str, selector: &str, waiting: &Waiting) -> Result<(), String> {
    let api: Api<ModelDeployment> = Api::namespaced(client, namespace);
    let started = Instant::now();
    loop {
        let engines = match api.list(&ListParams::default().labels(selector)).await {
            Ok(listed) => listed.items,
            // Without the gateway, the release has no ModelDeployments, nor their definition.
            Err(kube::Error::Api(status)) if status.is_not_found() => return Ok(()),
            Err(e) => return Err(format!("listing ModelDeployments: {e}")),
        };
        let said = unready(&engines);
        if said.is_empty() {
            return Ok(());
        }
        // Each poll, so the waiting line throttles, says a change late, and says the same once a
        // minute.
        waiting.update(&engines_waiting(&said));
        if started.elapsed() >= ROLLOUT_TIMEOUT {
            return Err(format!(
                "{} weren't Ready in {}; l8s status says why",
                said.iter().map(|(e, _)| e.as_str()).collect::<Vec<_>>().join(", "),
                spoken(ROLLOUT_TIMEOUT)
            ));
        }
        tokio::time::sleep(ENGINES_POLL).await;
    }
}

/// What a wait for `unready` engines says: each with its reason.
pub fn engines_waiting(unready: &[(String, String)]) -> String {
    unready
        .iter()
        .map(|(engine, why)| format!("engine {engine}, {why}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Each of `engines` that isn't Ready, with its `Ready` condition's reason; `l8s status` gives the
/// whole of why.
pub fn unready(engines: &[ModelDeployment]) -> Vec<(String, String)> {
    engines
        .iter()
        .filter(|engine| condition(engine.status.as_ref(), "Ready").is_err())
        .map(|engine| {
            let reason = engine
                .status
                .iter()
                .flat_map(|s| &s.conditions)
                .find(|c| c.type_ == "Ready")
                .map_or("not yet seen by the gateway", |c| c.reason.as_str());
            (engine.metadata.name.clone().unwrap_or_default(), reason.to_owned())
        })
        .collect()
}

/// A pod the scheduler found no Node with free memory for.
#[derive(Debug, PartialEq, Eq)]
pub enum ShortOfMemory {
    /// It requests more than the allocatable memory of any Node it may run on, so it can't ever start.
    Never(String),
    /// Some Node could hold it once memory frees, as when an upgrade's old pod ends or an
    /// autoscaler adds a Node.
    ForNow(String),
}

/// A Kubernetes quantity, such as `7698Mi` or `16314040Ki`, in bytes.
pub fn bytes(quantity: &str) -> Option<f64> {
    let units = [
        ("Ki", 1024f64),
        ("Mi", 1024f64.powi(2)),
        ("Gi", 1024f64.powi(3)),
        ("Ti", 1024f64.powi(4)),
        ("Pi", 1024f64.powi(5)),
        ("Ei", 1024f64.powi(6)),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
        ("m", 1e-3),
    ];
    let (number, scale) = units
        .iter()
        .find_map(|(suffix, scale)| quantity.strip_suffix(suffix).map(|n| (n, *scale)))
        .unwrap_or((quantity, 1.0));
    number.parse::<f64>().ok().map(|n| n * scale)
}

/// Whether one of `pods` waits because the scheduler found no Node with the memory it requests, and
/// whether any of `nodes` it may run on could ever hold it, which only a Node's allocatable memory,
/// read, can rule out; with how to give WSL more where a Node runs in it, as Rancher Desktop's on
/// Windows does.
pub fn short_of_memory(pods: &[Pod], nodes: &[Node]) -> Option<ShortOfMemory> {
    let (pod, message) = pods.iter().find_map(|pod| {
        pod.status
            .as_ref()?
            .conditions
            .as_ref()?
            .iter()
            .find(|c| {
                c.type_ == "PodScheduled"
                    && c.status == "False"
                    && c.reason.as_deref() == Some("Unschedulable")
                    && c.message.as_deref().is_some_and(|m| m.contains("Insufficient memory"))
            })
            .and_then(|c| c.message.clone())
            .map(|message| (pod, message))
    })?;
    let requests: Vec<&str> = pod.spec.as_ref().map_or_else(Vec::new, |s| {
        s.containers
            .iter()
            .filter_map(|c| c.resources.as_ref()?.requests.as_ref()?.get("memory"))
            .map(|q| q.0.as_str())
            .collect()
    });
    let requested = requests.iter().filter_map(|q| bytes(q)).sum::<f64>();
    let largest = nodes
        .iter()
        .filter(|n| pod.spec.as_ref().is_none_or(|spec| may_run_on(spec, n)))
        .filter_map(|n| bytes(&n.status.as_ref()?.allocatable.as_ref()?.get("memory")?.0))
        .reduce(f64::max);
    let fix = memory_fix(nodes);
    let name = pod.metadata.name.as_deref().unwrap_or("a pod");
    let requested_text = requests.join(" and ");
    let message = message.trim();
    Some(if largest.is_some_and(|largest| requested > largest) {
        ShortOfMemory::Never(format!(
            "{name}'s pod requests {requested_text} of memory, more than the allocatable memory of any Node it may run on: {message} To fit it, {fix}"
        ))
    } else {
        ShortOfMemory::ForNow(format!(
            "{name}'s pod waits for {requested_text} of memory, which no Node has free now: {message} If nothing frees it, {fix}"
        ))
    })
}

/// How to give a pod of `nodes` more memory: in WSL, where a Node runs in it, as Rancher Desktop's
/// on Windows does, else by asking for less.
pub fn memory_fix(nodes: &[Node]) -> &'static str {
    let wsl = nodes.iter().any(|node| {
        node.status
            .as_ref()
            .and_then(|s| s.node_info.as_ref())
            .is_some_and(|info| info.kernel_version.contains("WSL2"))
    });
    if wsl {
        "Kubernetes runs in WSL, which gets half the computer's memory unless told otherwise: put memory=10GB, or more, under [wsl2] in %UserProfile%\\.wslconfig, run wsl --shutdown, and l8s install again"
    } else {
        "free memory on the Node, or serve a smaller model, a shorter ctxSize, or a lower engineParallel, and run l8s install again"
    }
}

/// Whether every replica `deployment` asks for runs its newest template and is ready, as
/// `kubectl rollout status` waits for; a Deployment scaled up after it last progressed counts
/// only once the new replicas are ready.
pub fn is_rolled_out(deployment: &Deployment) -> bool {
    let want = deployment.spec.replicas.unwrap_or(1);
    deployment.status.as_ref().is_some_and(|s| {
        s.observed_generation >= deployment.metadata.generation
            && s.updated_replicas.unwrap_or(0) >= want
            && s.available_replicas.unwrap_or(0) >= want
            && s.replicas.unwrap_or(0) <= want
    })
}

pub fn is_ready(node: &Node) -> bool {
    node.status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
}

/// Applies the custom resource definitions in `path` server-side as helm, taking their fields, except
/// those the CRD chart's release owns, which must be at the version of the chart in `chart`'s metadata.
async fn apply_definitions(client: Client, path: &Path, chart: &Path, namespace: &str) -> Result<(), String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let definitions: Vec<CustomResourceDefinition> =
        serde_saphyr::from_multiple(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let version = ChartVersion::read(chart)?.version;
    let refused = unreadable(&client, namespace).await?;
    if !refused.is_empty() {
        return Err(refused.join("\n"));
    }
    let api: Api<CustomResourceDefinition> = Api::all(client);
    let apply = PatchParams::apply("helm").force();
    for definition in definitions {
        let name = definition.metadata.name.clone().unwrap_or_default();
        let existing = match api.get_opt(&name).await {
            Ok(existing) => existing,
            // Whoever may not read the definitions may not apply them either, as the apply below says.
            Err(kube::Error::Api(status)) if status.is_forbidden() => None,
            Err(e) => return Err(format!("reading CustomResourceDefinition {name}: {e}")),
        };
        // An apply as helm drops the ownership a Helm release's own apply wrote, which its next upgrade needs.
        if let Some(existing) = existing
            && let Some(release) = existing.metadata.annotations.as_ref().and_then(|a| a.get(HELM_RELEASE))
        {
            let namespace = existing
                .metadata
                .annotations
                .as_ref()
                .and_then(|a| a.get("meta.helm.sh/release-namespace"))
                .map_or("lemonade", String::as_str);
            match existing.metadata.labels.as_ref().and_then(|l| l.get(CHART_VERSION)) {
                None => {
                    return Err(format!(
                        "Helm release {release}, in {namespace}, owns CustomResourceDefinition {name}, and isn't the CRD chart, which labels each definition with its version: move the definitions to the CRD chart as other-distributions.md says"
                    ));
                }
                Some(held) if *held != version => {
                    return Err(format!(
                        "Helm release {release} holds CustomResourceDefinition {name} at lemonnetes-crds {held}, and this chart is {version}: run the l8s of lemonnetes-crds {held}, or move it to {version} with\n  helm upgrade --install {release} oci://ghcr.io/lemonade-sdk/charts/lemonnetes-crds --version {version} -n {namespace}"
                    ));
                }
                Some(_) => {
                    crate::console::note(&format!(
                        "l8s: Helm release {release} owns CustomResourceDefinition {name}, so l8s leaves it to that release"
                    ));
                    continue;
                }
            }
        }
        match api.patch(&name, &apply, &Patch::Apply(&definition)).await {
            Ok(_) => {}
            Err(kube::Error::Api(status)) if status.is_forbidden() => {
                crate::console::note(
                    "l8s: you may not apply custom resource definitions, so the cluster's stay as a cluster admin applied them, as other-distributions.md says",
                );
                return Ok(());
            }
            Err(e) => {
                return Err(format!("applying CustomResourceDefinition {name}: {e}"));
            }
        }
    }
    Ok(())
}

/// Why the upgrade stops, for Sessions and Tools this version can't read, which would make the
/// gateway refuse every request.
async fn unreadable(client: &Client, namespace: &str) -> Result<Vec<String>, String> {
    let sessions = listed(client, ApiResource::erase::<Session>(&()), namespace).await?;
    let tools = listed(client, ApiResource::erase::<Tool>(&()), namespace).await?;
    Ok(refusals(failing::<Session>(&sessions), failing::<Tool>(&tools)))
}

/// The fields of a Tool that never change in place, which change from `live` to `rendered`, each
/// as "field changes from … to …".
fn fixed_changes(live: &ToolSpec, rendered: &ToolSpec) -> Vec<String> {
    let list = |items: Vec<&str>| format!("[{}]", items.join(", "));
    let shown = |spec: &ToolSpec| {
        [
            (
                "server",
                format!("{}:{}{}", spec.server.service_name, spec.server.port, spec.server.path),
            ),
            ("capabilities.internet", spec.capabilities.internet.to_string()),
            // A set, in any order.
            (
                "approvedFor",
                list(
                    spec.approved_for
                        .iter()
                        .map(String::as_str)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                ),
            ),
            ("isolation", format!("{:?}", spec.isolation)),
            // A list keyed by name, so in any order.
            (
                "tools",
                list(
                    spec.tools
                        .iter()
                        .map(|t| t.name.as_str())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                ),
            ),
        ]
    };
    shown(live)
        .into_iter()
        .zip(shown(rendered))
        .filter(|((_, was), (_, will))| was != will)
        .map(|((field, was), (_, will))| format!("{field} changes from {was} to {will}"))
        .collect()
}

/// Each of `manifests`' Tools that would change a fixed field of the `live` Tool of its name, with
/// how.
fn changed_tools(manifests: &[Value], live: &[Tool]) -> Vec<(String, String)> {
    manifests
        .iter()
        .filter(|m| m.get("kind").and_then(Value::as_str) == Some("Tool"))
        .filter_map(|manifest| {
            let name = manifest.pointer("/metadata/name").and_then(Value::as_str)?;
            let spec = serde_json::from_value::<ToolSpec>(manifest.get("spec")?.clone()).ok()?;
            let was = live.iter().find(|t| t.metadata.name.as_deref() == Some(name))?;
            let changes = fixed_changes(&was.spec, &spec);
            (!changes.is_empty()).then(|| (name.to_owned(), changes.join(", and ")))
        })
        .collect()
}

/// Deletes each of the Tools in `namespace` that `manifests`, what `then` applies, would change in
/// a fixed field, which a Tool never does in place, so `then` creates it again.
async fn delete_changed_tools(client: Client, namespace: &str, manifests: &[Value], then: &str) -> Result<(), String> {
    let tools: Api<Tool> = Api::namespaced(client, namespace);
    let live = match tools.list(&ListParams::default()).await {
        Ok(listed) => listed.items,
        // No such kind yet, as before a first install.
        Err(kube::Error::Api(status)) if status.is_not_found() => return Ok(()),
        Err(e) => return Err(format!("reading the Tools in {namespace}: {e}")),
    };
    for (name, why) in changed_tools(manifests, &live) {
        match tools.delete(&name, &DeleteParams::default()).await {
            Ok(_) => crate::console::note(&format!(
                "l8s: deleting Tool {name}, whose {why}, which a Tool never does in place; {then} creates it again"
            )),
            Err(kube::Error::Api(status)) if status.is_not_found() => {}
            Err(kube::Error::Api(status)) if status.is_forbidden() => {
                return Err(format!(
                    "Tool {name}'s {why}, which a Tool never does in place, and you may not delete it: ask a cluster admin to run kubectl delete tool {name} -n {namespace}, then run l8s install again"
                ));
            }
            Err(e) => return Err(format!("deleting Tool {name}: {e}")),
        }
    }
    Ok(())
}

/// Deletes each of the release's Tools whose fixed fields the upgrade `dry_run` renders, its server
/// dry run with the chart's refusal of such a change standing down, would change, which a Tool
/// never does in place, so the upgrade creates it again.
async fn replace_tools(
    client: Client,
    namespace: &str,
    (release, status): (&str, &Run),
    dry_run: &Run,
) -> Result<(), String> {
    let has_tools = Api::<Tool>::namespaced(client.clone(), namespace)
        .list(&ListParams::default().limit(1))
        .await
        .is_ok_and(|listed| !listed.items.is_empty());
    if !has_tools {
        return Ok(());
    }
    let (program, args) = status.argv.split_first().ok_or("no helm")?;
    let shown = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    // A release Helm doesn't know yet holds nothing.
    if shown.status.success() {
        let read: Value = serde_json::from_slice(&shown.stdout).map_err(|e| format!("reading {status}: {e}"))?;
        let state = read.pointer("/info/status").and_then(Value::as_str).unwrap_or_default();
        held(state, release, &status.to_string())?;
    }
    let (program, args) = dry_run.argv.split_first().ok_or("no helm")?;
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "{dry_run} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let (manifests, _) = crate::cluster::fits::rendered(&output.stdout)?;
    delete_changed_tools(client, namespace, &manifests, "the upgrade").await
}

/// Refuses to delete a Tool while Helm holds `release` as `status` for another operation, which may
/// still need it, saying how to `check` it.
fn held(status: &str, release: &str, check: &str) -> Result<(), String> {
    if status.starts_with("pending-") || status == "uninstalling" {
        return Err(format!(
            "Helm holds release {release} as {status}, so another install, upgrade, or rollback may still be running and need its Tools, and l8s deletes none: check with {check}, and run l8s again once it's done"
        ));
    }
    Ok(())
}

/// The release's `history`, oldest first, as `helm history` lists it, or none if it can't.
fn history(settings: &Settings) -> Vec<Value> {
    helm_output(settings, &["history", &settings.release, "-o", "json"])
        .ok()
        .and_then(|history| serde_json::from_str(&history).ok())
        .unwrap_or_default()
}

/// The revision `history` says serves, the newest deployed, read before an upgrade.
fn serving(history: &[Value]) -> Option<i64> {
    history.iter().rev().find(|r| r["status"] == "deployed")?["revision"].as_i64()
}

/// Whether `history`, read after a failed upgrade, shows Helm's own rollback unfinished: its
/// newest revision didn't deploy.
fn rollback_failed(history: &[Value]) -> bool {
    history.last().is_some_and(|r| r["status"] != "deployed")
}

/// After an upgrade that failed and whose rollback Helm couldn't finish, as when the upgrade
/// recreated a Tool with fixed fields the rollback can't change in place: deletes each such Tool,
/// rolls back to `revision`, the one serving before the upgrade, and says what it did.
async fn roll_back_again(client: Client, settings: &Settings, revision: i64) -> Result<String, String> {
    let release = &settings.release;
    let history = history(settings);
    if !rollback_failed(&history) {
        return Ok(String::new());
    }
    let status = history.last().and_then(|r| r["status"].as_str()).unwrap_or_default();
    held(
        status,
        release,
        &format!("helm status {release} -n {}", settings.namespace),
    )?;
    let manifest = helm_output(
        settings,
        &["get", "manifest", release, "--revision", &revision.to_string()],
    )?;
    let manifests: Vec<Value> =
        serde_saphyr::from_multiple(&manifest).map_err(|e| format!("reading revision {revision}'s manifest: {e}"))?;
    delete_changed_tools(client, &settings.namespace, &manifests, "the rollback").await?;
    helm_output(
        settings,
        &["rollback", release, &revision.to_string(), "--timeout", "30m"],
    )
    .map_err(|e| format!("rolling back to revision {revision} after Helm's own rollback failed: {e}"))?;
    Ok(format!(
        "\nHelm's rollback couldn't finish, so l8s rolled {release} back to revision {revision}, the one serving before the upgrade"
    ))
}

/// Every object of `resource` on the cluster, or, for someone who may list them only in
/// `namespace`, the release's, those there.
async fn listed(client: &Client, resource: ApiResource, namespace: &str) -> Result<Vec<DynamicObject>, String> {
    let params = ListParams::default();
    let listed = match Api::<DynamicObject>::all_with(client.clone(), &resource)
        .list(&params)
        .await
    {
        Err(kube::Error::Api(status)) if status.is_forbidden() => {
            Api::<DynamicObject>::namespaced_with(client.clone(), namespace, &resource)
                .list(&params)
                .await
        }
        listed => listed,
    };
    match listed {
        Ok(list) => Ok(list.items),
        // No such kind yet, as before a first install.
        Err(kube::Error::Api(status)) if status.is_not_found() => Ok(Vec::new()),
        Err(e) => Err(format!("reading {}s: {e}", resource.kind)),
    }
}

/// How many of `objects` don't read as a `K`.
fn failing<K: DeserializeOwned>(objects: &[DynamicObject]) -> usize {
    objects
        .iter()
        .filter(|object| {
            serde_json::to_value(object)
                .and_then(serde_json::from_value::<K>)
                .is_err()
        })
        .count()
}

/// The lines that stop an upgrade over `sessions` Sessions and `tools` Tools it can't read.
fn refusals(sessions: usize, tools: usize) -> Vec<String> {
    let mut lines = Vec::new();
    if sessions > 0 {
        lines.push(format!("{sessions} Sessions were issued by an earlier version, and this one can't read them, so the gateway would refuse every request: delete them with kubectl delete sessions.l8s.lemonade-server.ai -A --all, then issue new keys after the upgrade with l8s key create"));
    }
    if tools > 0 {
        lines.push(format!("{tools} Tools are in a shape this version can't read, and their fields can't change in place, so the gateway would refuse every request: delete them with kubectl delete tools.l8s.lemonade-server.ai -A --all; the upgrade re-creates the chart's, and re-apply any you made in the new shape"));
    }
    lines
}

/// A chart's version, and the Kubernetes versions it takes, from the metadata helm show chart
/// prints.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChartVersion {
    version: String,
    #[serde(default)]
    kube_version: Option<String>,
}

impl ChartVersion {
    /// The metadata at `path`, as helm show chart printed it.
    fn read(path: &Path) -> Result<Self, String> {
        serde_saphyr::from_str(&fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?)
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Refuses a cluster at `info` older than a `>=` `kubeVersion` allows, before l8s changes it;
    /// Helm's dry run checks any other constraint.
    fn takes(&self, info: &k8s_openapi::apimachinery::pkg::version::Info) -> Result<(), String> {
        let Some(constraint) = &self.kube_version else {
            return Ok(());
        };
        let Some(least) = constraint.strip_prefix(">=") else {
            return Ok(());
        };
        let numbers = |text: &str| -> Option<(u64, u64)> {
            let mut parts = text.trim_start_matches('v').split(['.', '-', '+']);
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        };
        let given = format!("{}.{}", info.major, info.minor.trim_end_matches('+'));
        let running = numbers(&given).or_else(|| numbers(&info.git_version));
        match (running, numbers(least)) {
            (Some(running), Some(least)) if running < least => Err(format!(
                "the cluster runs Kubernetes {}.{}, and the chart takes {constraint}, so l8s changed nothing there: upgrade the cluster one minor version at a time, as troubleshooting.md says, or install on another",
                running.0, running.1
            )),
            _ => Ok(()),
        }
    }
}

/// Compares `output` with `tests/golden/<name>.txt`, with `/` as the separator on every OS; with
/// `L8S_BLESS` set, writes it instead.
#[cfg(test)]
pub fn golden(name: &str, output: &impl fmt::Display) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format!("{name}.txt"));
    let text = output.to_string().replace('\\', "/");
    if std::env::var_os("L8S_BLESS").is_some() {
        fs::write(&path, &text).unwrap();
    }
    let want = fs::read_to_string(&path).unwrap().replace('\r', "");
    assert_eq!(text, want, "{name}: run with L8S_BLESS=1 to write it again");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_cluster;

    #[test]
    fn devices_given_leave_out_every_other_device_the_release_has() {
        let wanted = json!({"amd.com/gpu": 0, "devic.es/npu": 1});
        let release = json!({
            "devices": {"amd.com/gpu-pro-w7900": 1, "amd.com/gpu": 1},
            "resources": {
                "limits": {"amd.com/gpu": 1, "cpu": "8", "memory": "8Gi", "hugepages-2Mi": "1Gi"},
                "requests": {"example.com/gpu": 1, "ephemeral-storage": "1Gi"}
            }
        });
        assert_eq!(
            device_values(&wanted, Some(&release)),
            json!({
                "devices": {"amd.com/gpu": 0, "amd.com/gpu-pro-w7900": 0, "devic.es/npu": 1},
                "resources": {"limits": {"amd.com/gpu": 0}, "requests": {"example.com/gpu": 0}}
            })
        );
        // A device asked for takes its count in resources too, which Kubernetes holds equal to the limit devices set.
        let npu_zeroed = json!({"resources": {"requests": {"devic.es/npu": 0}}});
        assert_eq!(
            device_values(&wanted, Some(&npu_zeroed)),
            json!({"devices": wanted, "resources": {"requests": {"devic.es/npu": 1}}})
        );
        assert_eq!(device_values(&wanted, None), json!({"devices": wanted}));
        assert_eq!(
            device_values(&wanted, Some(&json!({"devices": null}))),
            json!({"devices": wanted})
        );
    }

    #[test]
    fn a_cluster_older_than_the_chart_s_kube_version_is_refused() {
        let version = |major: &str, minor: &str, git: &str| k8s_openapi::apimachinery::pkg::version::Info {
            major: major.to_owned(),
            minor: minor.to_owned(),
            git_version: git.to_owned(),
            ..Default::default()
        };
        let chart: ChartVersion = serde_saphyr::from_str(
            &fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes/Chart.yaml"))
                .unwrap(),
        )
        .unwrap();
        let takes = |info| chart.takes(&info);
        assert_eq!(takes(version("1", "36", "v1.36.4")), Ok(()));
        assert_eq!(takes(version("1", "37+", "v1.37.2-gke.1")), Ok(()));
        assert_eq!(takes(version("", "", "v1.37.2+k3s1")), Ok(()));
        let refused = takes(version("1", "35", "v1.35.1")).unwrap_err();
        assert!(
            refused.starts_with(
                "the cluster runs Kubernetes 1.35, and the chart takes >=1.36.0-0, so l8s changed nothing there"
            ),
            "{refused}"
        );
        assert!(takes(version("", "", "v1.35.2+k3s1")).is_err());
    }

    #[test]
    fn a_session_this_version_can_t_read_stops_the_upgrade() {
        let session = |field: &str| -> DynamicObject {
            serde_json::from_value(json!({
                "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
                "kind": "Session",
                "metadata": {"name": field, "namespace": "lemonade"},
                "spec": {"label": [], field: "2099-01-01T00:00:00Z"}
            }))
            .unwrap()
        };
        let sessions = [session("expirationTime"), session("expiresAt")];
        assert_eq!(failing::<Session>(&sessions), 1);
        assert_eq!(
            refusals(failing::<Session>(&sessions), 0),
            [
                "1 Sessions were issued by an earlier version, and this one can't read them, so the gateway would refuse every request: delete them with kubectl delete sessions.l8s.lemonade-server.ai -A --all, then issue new keys after the upgrade with l8s key create"
            ]
        );
    }

    #[test]
    fn a_rollback_helm_couldn_t_finish_goes_back_to_the_revision_that_served_before_the_upgrade() {
        let history = |statuses: &[&str]| -> Vec<Value> {
            statuses
                .iter()
                .zip(1..)
                .map(|(status, revision)| json!({"revision": revision, "status": status}))
                .collect()
        };
        // Read before the upgrade: the revision serving then.
        assert_eq!(serving(&history(&["superseded", "deployed"])), Some(2));
        assert_eq!(serving(&history(&["deployed"])), Some(1));
        assert_eq!(serving(&history(&["failed"])), None);
        // Read after a failed upgrade: Helm's own rollback finished, or nothing changed.
        assert!(!rollback_failed(&history(&["superseded", "failed", "deployed"])));
        assert!(!rollback_failed(&history(&["deployed"])));
        // release-prep's K3s history: Helm marks the failed upgrade, and its failed rollback,
        // superseded once it tries again, so only the revision read before names the one to go to.
        assert!(rollback_failed(&history(&[
            "deployed",
            "superseded",
            "superseded",
            "failed"
        ])));
    }

    #[test]
    fn the_tools_a_rollback_would_change_in_place_are_named_from_its_revision_s_manifest() {
        let live: Tool = serde_json::from_value(json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1", "kind": "Tool",
            "metadata": {"name": "code-runner", "namespace": "lemonade"},
            "spec": {
                "server": {"serviceName": "lemonade-code-runner", "port": 8080, "path": "/mcp"},
                "capabilities": {"internet": false}, "approvedFor": [], "isolation": "PerCall",
                "tools": [{"name": "run", "description": "Runs a program.", "inputSchema": {"type": "object"}}]
            }
        }))
        .unwrap();
        let manifest = "apiVersion: v1\nkind: Service\nmetadata: {name: lemonade-code-runner}\n---\napiVersion: l8s.lemonade-server.ai/v1alpha1\nkind: Tool\nmetadata: {name: code-runner}\nspec:\n  server: {serviceName: lemonade-code-runner, port: 8080, path: /mcp}\n  capabilities: {internet: false}\n  approvedFor: [finance]\n  isolation: PerCall\n  tools: [{name: run, description: Runs a program., inputSchema: {type: object}}]\n";
        let manifests: Vec<Value> = serde_saphyr::from_multiple(manifest).unwrap();
        assert_eq!(
            changed_tools(&manifests, &[live]),
            [(
                "code-runner".to_owned(),
                "approvedFor changes from [] to [finance]".to_owned()
            )]
        );
    }

    #[test]
    fn no_tool_goes_while_helm_holds_the_release_for_another_operation() {
        for status in ["pending-install", "pending-upgrade", "pending-rollback", "uninstalling"] {
            let refused = held(status, "lemonade", "helm status lemonade -n lemonade").unwrap_err();
            assert!(
                refused.starts_with(&format!("Helm holds release lemonade as {status}"))
                    && refused.contains("helm status lemonade -n lemonade"),
                "{refused}"
            );
        }
        for status in ["deployed", "failed", "superseded"] {
            assert_eq!(held(status, "lemonade", "helm status lemonade -n lemonade"), Ok(()));
        }
    }

    #[test]
    fn the_same_tools_in_another_order_are_the_same_tools() {
        let spec = |names: &[&str]| -> ToolSpec {
            let tools: Vec<Value> = names
                .iter()
                .map(|name| json!({"name": name, "description": "A tool.", "inputSchema": {"type": "object"}}))
                .collect();
            serde_json::from_value(json!({
                "server": {"serviceName": "lemonade-docs-fetch", "port": 8080, "path": "/mcp"},
                "capabilities": {"internet": true},
                "approvedFor": [],
                "isolation": "PerCall",
                "tools": tools
            }))
            .unwrap()
        };
        assert_eq!(
            fixed_changes(&spec(&["search", "fetch"]), &spec(&["fetch", "search"])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn approvals_in_another_order_are_the_same_approvals() {
        let spec = |approved: &[&str]| -> ToolSpec {
            serde_json::from_value(json!({
                "server": {"serviceName": "lemonade-code-runner", "port": 8080, "path": "/mcp"},
                "capabilities": {"internet": false},
                "approvedFor": approved,
                "isolation": "PerCall",
                "tools": [{"name": "run", "description": "Runs a program.", "inputSchema": {"type": "object"}}]
            }))
            .unwrap()
        };
        assert_eq!(
            fixed_changes(&spec(&["legal", "finance"]), &spec(&["finance", "legal"])),
            Vec::<String>::new()
        );
    }

    #[test]
    fn a_chart_tool_whose_fixed_fields_change_is_named_with_each_change() {
        let spec = |approved: &[&str], port: i32, path: Option<&str>| -> ToolSpec {
            let mut server = json!({"serviceName": "lemonade-code-runner", "port": port});
            if let Some(path) = path {
                server["path"] = json!(path);
            }
            serde_json::from_value(json!({
                "server": server,
                "capabilities": {"internet": false},
                "approvedFor": approved,
                "isolation": "PerCall",
                "tools": [{"name": "run", "description": "Runs a program.", "inputSchema": {"type": "object"}}]
            }))
            .unwrap()
        };
        // The API server defaults the path the chart leaves out.
        let live = spec(&["finance"], 8080, Some("/mcp"));
        assert_eq!(
            fixed_changes(&live, &spec(&["finance"], 8080, None)),
            Vec::<String>::new()
        );
        assert_eq!(
            fixed_changes(&live, &spec(&[], 8080, None)),
            ["approvedFor changes from [finance] to []"]
        );
        assert_eq!(
            fixed_changes(&live, &spec(&[], 9090, None)),
            [
                "server changes from lemonade-code-runner:8080/mcp to lemonade-code-runner:9090/mcp",
                "approvedFor changes from [finance] to []"
            ]
        );
    }

    #[test]
    fn a_tool_in_a_shape_this_version_can_t_read_stops_the_upgrade() {
        let tool = |isolation: &str| -> DynamicObject {
            serde_json::from_value(json!({
                "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
                "kind": "Tool",
                "metadata": {"name": isolation, "namespace": "lemonade"},
                "spec": {
                    "server": {"serviceName": "lemonade-code-runner", "port": 8080},
                    "capabilities": {"internet": false},
                    "approvedFor": [],
                    "isolation": isolation,
                    "tools": [{"name": "run", "description": "Runs a program.", "inputSchema": {"type": "object"}}]
                }
            }))
            .unwrap()
        };
        let tools = [tool("PerCall"), tool("perCall")];
        assert_eq!(failing::<Tool>(&tools), 1);
        assert_eq!(
            refusals(0, failing::<Tool>(&tools)),
            [
                "1 Tools are in a shape this version can't read, and their fields can't change in place, so the gateway would refuse every request: delete them with kubectl delete tools.l8s.lemonade-server.ai -A --all; the upgrade re-creates the chart's, and re-apply any you made in the new shape"
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "run by a_step_s_output_goes_to_standard_error_so_standard_output_holds_only_l8s_s_own"]
    fn a_step_that_prints() {
        Run::new(["sh", "-c", "echo l8s-step-printed"]).run(None).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_step_s_output_goes_to_standard_error_so_standard_output_holds_only_l8s_s_own() {
        let ran = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "plan::tests::a_step_that_prints",
                "--test-threads=1",
            ])
            .output()
            .unwrap();
        assert!(ran.status.success(), "{ran:?}");
        let (stdout, stderr) = (
            String::from_utf8_lossy(&ran.stdout),
            String::from_utf8_lossy(&ran.stderr),
        );
        assert!(stdout.contains("1 passed"), "{stdout}");
        assert!(!stdout.contains("l8s-step-printed"), "{stdout}");
        assert!(stderr.contains("l8s-step-printed"), "{stderr}");
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_node_made_again_under_its_name_takes_no_label_meant_for_the_one_before() {
        let client = test_cluster().await;
        let nodes: Api<Node> = Api::all(client.clone());
        let name = format!("l8s-plan-test-uid-{}", std::process::id());
        // Tainted, so no other test's pod is scheduled to it.
        let node: Node = serde_json::from_value(json!({
            "metadata": {"name": name},
            "spec": {"taints": [{"key": "l8s.lemonade-server.ai/plan-test", "effect": "NoSchedule"}]},
        }))
        .unwrap();
        let make = || async {
            nodes
                .create(&kube::api::PostParams::default(), &node)
                .await
                .unwrap()
                .metadata
                .uid
                .unwrap()
        };
        let before = make().await;
        nodes.delete(&name, &kube::api::DeleteParams::default()).await.unwrap();
        let after = make().await;
        let label = |uid: &str| Kube::LabelNode {
            node: name.clone(),
            label: "l8s.lemonade-server.ai/plan-test".to_owned(),
            value: "true".to_owned(),
            uid: Some(uid.to_owned()),
        };
        let refused = label(&before).run(client.clone()).await;
        let unlabeled = nodes.get(&name).await;
        let set = label(&after).run(client.clone()).await;
        let labeled = nodes.get(&name).await;
        let deleted = nodes.delete(&name, &kube::api::DeleteParams::default()).await;
        let labels = |node: Node| node.metadata.labels.unwrap_or_default();
        let (unlabeled, labeled) = (labels(unlabeled.unwrap()), labels(labeled.unwrap()));
        set.unwrap();
        deleted.unwrap();
        let refused = refused.unwrap_err();
        assert!(refused.contains("made again"), "{refused}");
        assert!(!unlabeled.contains_key("l8s.lemonade-server.ai/plan-test"));
        assert_eq!(
            labeled.get("l8s.lemonade-server.ai/plan-test").map(String::as_str),
            Some("true")
        );
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_rollout_past_every_node_s_memory_stops_within_a_minute_on_a_real_cluster() {
        let client = test_cluster().await;
        let namespace = "l8s-plan-test-memory";
        Kube::Namespace(namespace.to_owned()).run(client.clone()).await.unwrap();
        let deployment: Deployment = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "too-big"},
            "spec": {
                "selector": {"matchLabels": {"app": "too-big"}},
                "template": {
                    "metadata": {"labels": {"app": "too-big"}},
                    "spec": {
                        "securityContext": {"runAsNonRoot": true, "runAsUser": 65532, "seccompProfile": {"type": "RuntimeDefault"}},
                        "containers": [{
                            "name": "pause",
                            "image": "registry.k8s.io/pause:3.10",
                            "resources": {"requests": {"memory": "1000Ti"}},
                            "securityContext": {"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}}
                        }]
                    }
                }
            }
        }))
        .unwrap();
        Api::<Deployment>::namespaced(client.clone(), namespace)
            .patch(
                "too-big",
                &PatchParams::apply("l8s-plan-test").force(),
                &Patch::Apply(&deployment),
            )
            .await
            .unwrap();
        let started = Instant::now();
        let refused = Kube::Rollout {
            namespace: namespace.to_owned(),
            deployment: "too-big".to_owned(),
        }
        .run(client.clone())
        .await;
        let elapsed = started.elapsed();
        Api::<Namespace>::all(client)
            .delete(namespace, &kube::api::DeleteParams::default())
            .await
            .unwrap();
        let refused = refused.unwrap_err();
        assert!(elapsed < Duration::from_mins(1), "{elapsed:?}");
        assert!(refused.starts_with("too-big-"), "{refused}");
        // Other tests may add Nodes to the cluster meanwhile, so only the memory counts.
        assert!(
            refused.contains(
                "'s pod requests 1000Ti of memory, more than the allocatable memory of any Node it may run on: "
            ) && refused.contains("Insufficient memory"),
            "{refused}"
        );
    }

    #[tokio::test]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_namespace_another_tool_set_to_another_pod_security_level_is_named_and_left_as_it_is() {
        let client = test_cluster().await;
        let name = "l8s-plan-test-privileged";
        let namespaces = Api::<Namespace>::all(client.clone());
        let labeled = serde_json::json!({"metadata": {"labels": {PSA_ENFORCE: "privileged"}}});
        let as_kubectl_label = PatchParams {
            field_manager: Some("kubectl-label".to_owned()),
            ..PatchParams::default()
        };
        namespaces
            .create(
                &kube::api::PostParams::default(),
                &serde_json::from_value(serde_json::json!({"metadata": {"name": name}})).unwrap(),
            )
            .await
            .unwrap();
        namespaces
            .patch(name, &as_kubectl_label, &Patch::Merge(&labeled))
            .await
            .unwrap();
        let refused = Kube::Namespace(name.to_owned()).run(client.clone()).await;
        let level = namespaces.get(name).await.unwrap().metadata.labels.unwrap()[PSA_ENFORCE].clone();
        namespaces
            .delete(name, &kube::api::DeleteParams::default())
            .await
            .unwrap();
        let refused = refused.unwrap_err();
        assert!(
            refused.contains(&format!(
                "Namespace {name} has {PSA_ENFORCE}=privileged, which another tool set"
            )),
            "{refused}"
        );
        assert!(refused.contains("--namespace"), "{refused}");
        assert_eq!(level, "privileged");
    }

    /// What a wait writes, as a log would hold it.
    #[derive(Clone, Default)]
    struct Written(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Written {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_k3s_off_l8s_s_networks_is_refused_before_its_installer_runs() {
        // kind's pods and Services are on 10.244.0.0/16 and 10.96.0.0/16, as an older K3s's were on 10.42 and 10.43.
        let kubeconfig = PathBuf::from(std::env::var("L8S_KUBECONFIG").unwrap());
        let settings = crate::test_support::alice(crate::config::Flags::default());
        let refused = Plan(vec![Step::K3sNetworks(kubeconfig)])
            .run(&settings)
            .await
            .unwrap_err();
        assert!(
            refused
                .starts_with("the K3s on this host runs its pods and Services outside 198.18.0.0/16 and 198.19.0.0/17"),
            "{refused}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_namespace_admin_s_upgrade_reads_the_tools_of_its_own_namespace() {
        let client = test_cluster().await;
        let crds = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes/crds/l8s.yaml");
        let chart = crds.parent().unwrap().parent().unwrap().join("Chart.yaml");
        apply_definitions(client.clone(), &crds, &chart, "default")
            .await
            .unwrap();
        let namespace = "l8s-plan-test-listed";
        Kube::Namespace(namespace.to_owned()).run(client.clone()).await.unwrap();
        let user = "l8s-plan-test-namespace-admin";
        let apply = PatchParams::apply("l8s-plan-test").force();
        let objects = [
            json!({"apiVersion": "rbac.authorization.k8s.io/v1", "kind": "Role",
                "metadata": {"name": user, "namespace": namespace},
                "rules": [{"apiGroups": ["l8s.lemonade-server.ai"], "resources": ["sessions", "tools"], "verbs": ["list"]}]}),
            json!({"apiVersion": "rbac.authorization.k8s.io/v1", "kind": "RoleBinding",
                "metadata": {"name": user, "namespace": namespace},
                "roleRef": {"apiGroup": "rbac.authorization.k8s.io", "kind": "Role", "name": user},
                "subjects": [{"apiGroup": "rbac.authorization.k8s.io", "kind": "User", "name": user}]}),
            json!({"apiVersion": "l8s.lemonade-server.ai/v1alpha1", "kind": "Tool",
                "metadata": {"name": "runner", "namespace": namespace},
                "spec": {"server": {"serviceName": "lemonade-code-runner", "port": 8080},
                    "capabilities": {"internet": false}, "approvedFor": [], "isolation": "PerCall",
                    "tools": [{"name": "run", "description": "Runs a program.", "inputSchema": {"type": "object"}}]}}),
        ];
        for object in objects {
            let object: DynamicObject = serde_json::from_value(object).unwrap();
            let kind = object.types.clone().unwrap();
            let (group, version) = kind.api_version.split_once('/').unwrap();
            let resource = ApiResource::from_gvk(&kube::api::GroupVersionKind::gvk(group, version, &kind.kind));
            // The definitions may take a moment to serve.
            for tried in 0..30 {
                let applied = Api::<DynamicObject>::namespaced_with(client.clone(), namespace, &resource)
                    .patch(object.metadata.name.as_deref().unwrap(), &apply, &Patch::Apply(&object))
                    .await;
                match applied {
                    Ok(_) => break,
                    Err(e) if tried == 29 => panic!("{e}"),
                    Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            }
        }
        let path = std::env::var("L8S_KUBECONFIG").unwrap();
        let mut config = kube::Config::from_custom_kubeconfig(
            kube::config::Kubeconfig::read_from(&path).unwrap(),
            &kube::config::KubeConfigOptions::default(),
        )
        .await
        .unwrap();
        config.auth_info.impersonate = Some(user.to_owned());
        let admin = Client::try_from(config).unwrap();
        let tools = listed(&admin, ApiResource::erase::<Tool>(&()), namespace).await;
        Api::<Namespace>::all(client)
            .delete(namespace, &kube::api::DeleteParams::default())
            .await
            .unwrap();
        let names: Vec<String> = tools.unwrap().into_iter().filter_map(|t| t.metadata.name).collect();
        assert_eq!(names, ["runner"]);
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn an_engine_wait_off_a_terminal_says_again_once_a_minute_while_nothing_changes() {
        let client = test_cluster().await;
        let crds = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes/crds/l8s.yaml");
        apply_definitions(
            client.clone(),
            &crds,
            &crds.parent().unwrap().parent().unwrap().join("Chart.yaml"),
            "default",
        )
        .await
        .unwrap();
        let namespace = "l8s-plan-test-engines";
        Kube::Namespace(namespace.to_owned()).run(client.clone()).await.unwrap();
        // An engine no gateway reads, so its reason stays the same.
        let engine: ModelDeployment = serde_json::from_value(serde_json::json!({
            "apiVersion": "l8s.lemonade-server.ai/v1alpha1",
            "kind": "ModelDeployment",
            "metadata": {"name": "waits", "labels": {"l8s-test": "engines"}},
            "spec": {"nodeName": "node-a", "modelName": "m", "trustedFor": [], "engineServiceName": "lemonade"}
        }))
        .unwrap();
        let api: Api<ModelDeployment> = Api::namespaced(client.clone(), namespace);
        // The definitions may take a moment to serve.
        for _ in 0..30 {
            if api
                .patch(
                    "waits",
                    &PatchParams::apply("l8s-plan-test").force(),
                    &Patch::Apply(&engine),
                )
                .await
                .is_ok()
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        let written = Written::default();
        let waiting = Waiting::lines(
            "waiting for the release's engines".to_owned(),
            Box::new(written.clone()),
        );
        let waited = tokio::time::timeout(
            Duration::from_secs(70),
            engines_ready(client.clone(), namespace, "l8s-test=engines", &waiting),
        )
        .await;
        Api::<Namespace>::all(client)
            .delete(namespace, &kube::api::DeleteParams::default())
            .await
            .unwrap();
        assert!(waited.is_err(), "the wait ended: {waited:?}");
        let text = String::from_utf8(written.0.lock().unwrap().clone()).unwrap();
        let said = text
            .lines()
            .filter(|line| line.ends_with(": engine waits, not yet seen by the gateway"))
            .count();
        assert_eq!(said, 2, "{text}");
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_rollout_off_a_terminal_says_why_its_pod_waits_then_that_it_rolled_out() {
        let client = test_cluster().await;
        let namespace = "l8s-plan-test-narrate";
        Kube::Namespace(namespace.to_owned()).run(client.clone()).await.unwrap();
        // pause -v prints its version and returns, so the pod turns Ready once the probe's delay ends.
        let deployment: Deployment = serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1",
            "kind": "Deployment",
            "metadata": {"name": "slow"},
            "spec": {
                "selector": {"matchLabels": {"app": "slow"}},
                "template": {
                    "metadata": {"labels": {"app": "slow"}},
                    "spec": {
                        "securityContext": {"runAsNonRoot": true, "runAsUser": 65532, "seccompProfile": {"type": "RuntimeDefault"}},
                        "containers": [{
                            "name": "pause",
                            "image": "registry.k8s.io/pause:3.10",
                            "readinessProbe": {"exec": {"command": ["/pause", "-v"]}, "initialDelaySeconds": 20, "periodSeconds": 2},
                            "securityContext": {"allowPrivilegeEscalation": false, "capabilities": {"drop": ["ALL"]}}
                        }]
                    }
                }
            }
        }))
        .unwrap();
        Api::<Deployment>::namespaced(client.clone(), namespace)
            .patch(
                "slow",
                &PatchParams::apply("l8s-plan-test").force(),
                &Patch::Apply(&deployment),
            )
            .await
            .unwrap();
        let written = Written::default();
        let waiting = Waiting::lines(
            format!("waiting for Deployment {namespace}/slow to roll out"),
            Box::new(written.clone()),
        );
        let started = Instant::now();
        let rolled = rollout(client.clone(), namespace, &["slow".to_owned()], &waiting).await;
        waiting.done(&format!("Deployment {namespace}/slow rolled out"));
        let elapsed = started.elapsed();
        Api::<Namespace>::all(client)
            .delete(namespace, &kube::api::DeleteParams::default())
            .await
            .unwrap();
        rolled.unwrap();
        let text = String::from_utf8(written.0.lock().unwrap().clone()).unwrap();
        assert!(elapsed >= Duration::from_secs(20), "{elapsed:?}");
        assert!(text.chars().all(|c| c == '\n' || !c.is_control()), "{text:?}");
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines.iter().any(|line| line
                .contains(" waiting for Deployment l8s-plan-test-narrate/slow to roll out: pod slow-")
                && line.ends_with(": pause is starting")),
            "{text}"
        );
        assert!(lines.len() <= 4, "{text}");
        let last = lines.last().unwrap();
        assert!(
            last.starts_with("l8s: 20") && last.contains("Z Deployment l8s-plan-test-narrate/slow rolled out, after "),
            "{text}"
        );
    }

    #[test]
    fn a_rollout_stops_only_for_a_pod_no_node_could_ever_hold_and_says_how_to_give_wsl_more() {
        let pod = |name: &str, memory: &str, scheduled: serde_json::Value| -> Pod {
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": name},
                "spec": {"containers": [{"name": "lemonade", "resources": {"requests": {"cpu": "500m", "memory": memory}}}]},
                "status": {"phase": "Pending", "conditions": [scheduled]}
            }))
            .unwrap()
        };
        let short = serde_json::json!({
            "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
            "message": "0/1 nodes are available: 1 Insufficient memory. preemption: 0/1 nodes are available: 1 No preemption victims found for incoming pod."
        });
        let node = |kernel, allocatable| crate::test_support::node("host-a", kernel, allocatable);
        let lemonade = pod("lemonade-5db48fcd7d-pkhhl", "7698Mi", short.clone());
        // Rancher Desktop's WSL at half of 16 GB: the request fits the Node, so other pods hold the rest.
        let Some(ShortOfMemory::ForNow(waits)) = short_of_memory(
            std::slice::from_ref(&lemonade),
            &[node("6.6.87.2-microsoft-standard-WSL2", "7962012Ki")],
        ) else {
            panic!("a request a Node could hold should wait")
        };
        assert!(
            waits.starts_with("lemonade-5db48fcd7d-pkhhl's pod waits for 7698Mi of memory, which no Node has free now: 0/1 nodes are available: 1 Insufficient memory."),
            "{waits}"
        );
        assert!(
            waits.ends_with("put memory=10GB, or more, under [wsl2] in %UserProfile%\\.wslconfig, run wsl --shutdown, and l8s install again"),
            "{waits}"
        );
        // An upgrade: the old pod, terminating, still holds its request while the new one waits.
        let mut old = pod(
            "lemonade-5db48fcd7d-old01",
            "7698Mi",
            serde_json::json!({"type": "PodScheduled", "status": "True"}),
        );
        old.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::UNIX_EPOCH,
        ));
        let new = pod("lemonade-7c9f8d6b5d-new01", "7698Mi", short.clone());
        assert!(matches!(
            short_of_memory(&[old, new], &[node("7.0.0-42-generic", "16Gi")]),
            Some(ShortOfMemory::ForNow(_))
        ));
        let Some(ShortOfMemory::Never(never)) = short_of_memory(
            &[pod("too-big-6f7c9d", "1000Ti", short.clone())],
            &[node("7.0.0-42-generic", "16Gi")],
        ) else {
            panic!("a request past every Node's allocatable memory should stop the wait")
        };
        assert!(
            never.starts_with("too-big-6f7c9d's pod requests 1000Ti of memory, more than the allocatable memory of any Node it may run on:"),
            "{never}"
        );
        assert!(
            never.ends_with("a lower engineParallel, and run l8s install again"),
            "{never}"
        );
        let taint = pod(
            "lemonade-5db48fcd7d-pkhhl",
            "7698Mi",
            serde_json::json!({"type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/1 nodes are available: 1 node(s) had untolerated taint {node.kubernetes.io/not-ready: }."}),
        );
        assert_eq!(short_of_memory(&[taint], &[node("7.0.0-42-generic", "16Gi")]), None);
        // A request of exactly a Node's allocatable memory fits it once the Node's other pods free it.
        assert!(matches!(
            short_of_memory(
                &[pod("exactly-6f7c9d", "16Gi", short.clone())],
                &[node("7.0.0-42-generic", "16Gi")]
            ),
            Some(ShortOfMemory::ForNow(_))
        ));
        // With no Node's allocatable memory read, as when listing Nodes failed, nothing says it can never fit.
        let unread: Node = serde_json::from_value(serde_json::json!({"metadata": {"name": "host-a"}})).unwrap();
        for nodes in [&[][..], std::slice::from_ref(&unread)] {
            assert!(matches!(
                short_of_memory(&[pod("too-big-6f7c9d", "1000Ti", short.clone())], nodes),
                Some(ShortOfMemory::ForNow(_))
            ));
        }
        assert_eq!(bytes("16314040Ki"), Some(16_314_040.0 * 1024.0));
        assert_eq!(bytes("1000Ti"), Some(1000.0 * 1024f64.powi(4)));
        assert_eq!(bytes("500m"), Some(0.5));
    }

    #[test]
    fn a_rollout_stops_for_a_pod_past_the_memory_of_the_node_it_s_pinned_to() {
        // Pinned to host-a by name, as the chart pins Lemonade, however large host-b is.
        let pinned: Pod = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "pinned-6f7c9d"},
            "spec": {
                "containers": [{"name": "lemonade", "resources": {"requests": {"memory": "8Gi"}}}],
                "affinity": {"nodeAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [
                    {"matchFields": [{"key": "metadata.name", "operator": "In", "values": ["host-a"]}]}]}}}
            },
            "status": {"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/2 nodes are available: 1 Insufficient memory, 1 node(s) didn't match Pod's node affinity/selector."
            }]}
        }))
        .unwrap();
        let node = |name: &str, allocatable: &str| -> Node {
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": name},
                "status": {"allocatable": {"memory": allocatable}}
            }))
            .unwrap()
        };
        let Some(ShortOfMemory::Never(never)) = short_of_memory(
            std::slice::from_ref(&pinned),
            &[node("host-a", "4Gi"), node("host-b", "32Gi")],
        ) else {
            panic!("a pod past the memory of the one Node it may run on should stop the wait")
        };
        assert!(
            never.starts_with("pinned-6f7c9d's pod requests 8Gi of memory, more than the allocatable memory of any Node it may run on:"),
            "{never}"
        );
        assert!(matches!(
            short_of_memory(&[pinned], &[node("host-a", "16Gi"), node("host-b", "32Gi")]),
            Some(ShortOfMemory::ForNow(_))
        ));
    }

    #[test]
    fn a_word_is_quoted_unless_the_shell_reads_it_as_it_is() {
        assert_eq!(quote("--set"), "--set");
        assert_eq!(quote("devices.amd.com/gpu=1"), "devices.amd.com/gpu=1");
        assert_eq!(quote("models={a,b}"), "'models={a,b}'");
        assert_eq!(quote(r"C:\l8s"), r"'C:\l8s'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote("a b"), "'a b'");
        assert_eq!(quote("$HOME"), "'$HOME'");
        assert_eq!(quote(""), "''");
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("l8s-plan-{name}-{}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    #[test]
    fn a_checked_input_is_read_once_and_passed_on_as_checked() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch("checked");
        let script = dir.join("install.sh");
        fs::write(&script, "echo k3s\n").unwrap();
        let out = dir.join("out");
        fs::write(&out, "old").unwrap();
        fs::set_permissions(&out, fs::Permissions::from_mode(0o644)).unwrap();
        let mut cat = Run::new(["cat"]);
        cat.stdin = Some(Input::File(script.clone()));
        cat.stdout = Some(out.clone());
        cat.stdin_sha256 = Some("0000000000000000000000000000000000000000000000000000000000000000");
        assert!(cat.run(None).unwrap_err().contains("not the pinned"));
        assert_eq!(fs::read_to_string(&out).unwrap(), "old");
        cat.stdin_sha256 = Some("a573c7e7cc74098d02593499cb6aa84f226f9382000f3a4fa5aa56b01f2bba97");
        cat.run(None).unwrap();
        assert_eq!(fs::read_to_string(&out).unwrap(), "echo k3s\n");
        assert_eq!(fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_check_stops_the_plan_before_a_step_reads_a_file_with_another_sha256() {
        let dir = scratch("check");
        let chart = dir.join("amd-gpu.tgz");
        fs::write(&chart, "echo k3s\n").unwrap();
        let read = dir.join("read");
        let settings = crate::test_support::settings(crate::config::Flags::default(), &dir, &dir);
        let plan = |sha256| {
            Plan(vec![
                Step::Check {
                    path: chart.clone(),
                    sha256,
                },
                Step::Run(Run::new([
                    "cp".to_owned(),
                    chart.display().to_string(),
                    read.display().to_string(),
                ])),
            ])
        };
        let refused = plan("0000000000000000000000000000000000000000000000000000000000000000")
            .run(&settings)
            .await
            .unwrap_err();
        assert!(refused.contains("not the pinned"), "{refused}");
        assert!(!read.exists());
        plan("a573c7e7cc74098d02593499cb6aa84f226f9382000f3a4fa5aa56b01f2bba97")
            .run(&settings)
            .await
            .unwrap();
        assert_eq!(fs::read_to_string(&read).unwrap(), "echo k3s\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_private_write_replaces_a_looser_file_whole() {
        use std::os::unix::fs::PermissionsExt;

        let dir = scratch("private");
        let path = dir.join("l8s/config.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"{}\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}\n");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_command_past_its_deadline_is_stopped_and_says_what_to_do() {
        let mut hangs = Run::new(["sleep", "30"]);
        hangs.deadline = Some((Duration::from_secs(1), "quit it, and try again"));
        let started = Instant::now();
        assert_eq!(
            hangs.run(None).unwrap_err(),
            "sleep didn't return within 1 s; quit it, and try again"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        let mut quick = Run::new(["true"]);
        quick.deadline = Some((Duration::from_secs(10), "quit it, and try again"));
        quick.run(None).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "runs sudo, which mustn't ask for a password, as on CI's Linux runners"]
    fn a_root_command_past_its_deadline_is_stopped_with_all_it_started() {
        let dir = scratch("root-deadline");
        let pids = dir.join("pids");
        let mut hangs = Run::root([
            "sh",
            "-c",
            r#"sleep 60 & echo $! > "$1"; sh -c 'sleep 60' & echo $! >> "$1"; wait"#,
            "sh",
            &pids.display().to_string(),
        ]);
        hangs.deadline = Some((Duration::from_secs(1), "quit it, and try again"));
        let started = Instant::now();
        assert_eq!(
            hangs.run(None).unwrap_err(),
            "sudo didn't return within 1 s; quit it, and try again"
        );
        assert!(started.elapsed() < Duration::from_secs(10));
        let pids = fs::read_to_string(&pids).unwrap();
        assert_eq!(pids.lines().count(), 2, "{pids}");
        let gone = Instant::now();
        while pids.lines().any(|pid| Path::new("/proc").join(pid).exists()) {
            assert!(gone.elapsed() < Duration::from_secs(5), "{pids} outlived the deadline");
            std::thread::sleep(Duration::from_millis(100));
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_logged_command_writes_its_output_and_errors_to_its_log_alone() {
        let dir = scratch("log");
        let log = dir.join("cache/rdctl-start.log");
        let mut fails = Run::new(["sh", "-c", "echo out; echo err >&2; exit 3"]);
        fails.log = Some(log.clone());
        assert_eq!(
            fails.to_string(),
            format!("sh -c 'echo out; echo err >&2; exit 3' > {} 2>&1", log.display())
        );
        assert_eq!(
            fails.run(None).unwrap_err(),
            format!("{fails} failed: exit status: 3; its output is in {}", log.display())
        );
        assert_eq!(fs::read_to_string(&log).unwrap(), "out\nerr\n");
        let mut again = Run::new(["echo", "again"]);
        again.log = Some(log.clone());
        again.run(None).unwrap();
        assert_eq!(fs::read_to_string(&log).unwrap(), "again\n");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_command_leaves_its_output_file_as_it_was() {
        let dir = scratch("failed");
        let out = dir.join("kubeconfig");
        fs::write(&out, "before").unwrap();
        let mut fails = Run::new(["false"]);
        fails.stdout = Some(out.clone());
        assert!(fails.run(None).is_err());
        assert_eq!(fs::read_to_string(&out).unwrap(), "before");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_install_waits_for_each_engine_not_yet_ready_and_says_its_reason() {
        let engine = |name: &str, ready: Option<(&str, &str)>| {
            let conditions = ready.map_or_else(Vec::new, |(status, reason)| {
                vec![serde_json::json!({
                    "type": "Ready", "status": status, "reason": reason, "message": "why",
                    "lastTransitionTime": "2026-12-16T00:00:00Z"
                })]
            });
            crate::test_support::engine(name, "node-a", "m", &[], &conditions)
        };
        let engines = [
            engine("ready", Some(("True", "EngineReady"))),
            engine("registering", Some(("False", "NotRegistered"))),
            engine("new", None),
        ];
        assert_eq!(
            unready(&engines),
            [
                ("registering".to_owned(), "NotRegistered".to_owned()),
                ("new".to_owned(), "not yet seen by the gateway".to_owned()),
            ]
        );
        assert_eq!(unready(&engines[..1]), []);
        assert_eq!(
            engines_waiting(&unready(&engines)),
            "engine registering, NotRegistered; engine new, not yet seen by the gateway"
        );
    }

    #[test]
    fn a_rollout_waits_for_replicas_scaled_up_after_it_last_progressed() {
        let deployment = |status: serde_json::Value| -> Deployment {
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": "lemonade", "generation": 3},
                "spec": {"replicas": 1, "selector": {}, "template": {}},
                "status": status
            }))
            .unwrap()
        };
        let scaled_up = deployment(serde_json::json!({
            "observedGeneration": 3, "replicas": 1, "updatedReplicas": 1, "unavailableReplicas": 1,
            "conditions": [{"type": "Progressing", "status": "True", "reason": "NewReplicaSetAvailable"}]
        }));
        assert!(!is_rolled_out(&scaled_up));
        let ready = deployment(serde_json::json!({
            "observedGeneration": 3, "replicas": 1, "updatedReplicas": 1, "readyReplicas": 1,
            "availableReplicas": 1
        }));
        assert!(is_rolled_out(&ready));
        let old = deployment(serde_json::json!({
            "observedGeneration": 2, "replicas": 1, "updatedReplicas": 1, "availableReplicas": 1
        }));
        assert!(!is_rolled_out(&old));
    }

    #[tokio::test]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG, Helm, and the internet"]
    async fn a_failed_upgrade_says_why_its_download_failed_though_helm_s_rollback_deleted_it() {
        let kubeconfig = std::env::var("L8S_KUBECONFIG").expect("set L8S_KUBECONFIG to the test cluster's kubeconfig");
        let dir = std::env::temp_dir().join(format!("l8s-rollback-{}", std::process::id()));
        let settings = Settings {
            helm: crate::test_support::helm(),
            ..crate::test_support::settings(
                crate::config::Flags {
                    kubeconfig: Some(PathBuf::from(kubeconfig)),
                    namespace: Some("l8s-plan-test-rollback".to_owned()),
                    release: Some(format!("l8s-rollback-{}", std::process::id())),
                    ..crate::config::Flags::default()
                },
                dir.join("config"),
                dir.join("cache"),
            )
        };
        let chart = dir.join("chart");
        fs::create_dir_all(chart.join("templates")).unwrap();
        fs::write(
            chart.join("Chart.yaml"),
            "apiVersion: v2\nname: rollback\nversion: 0.1.0\n",
        )
        .unwrap();
        // As the chart's download: a hook at each upgrade and rollback, under one name, so the
        // rollback's deletes the upgrade's.
        fs::write(
            chart.join("templates/download.yaml"),
            r#"apiVersion: batch/v1
kind: Job
metadata:
  name: {{ .Release.Name }}-download
  annotations:
    helm.sh/hook: pre-upgrade,pre-rollback
    helm.sh/hook-delete-policy: before-hook-creation
spec:
  backoffLimit: 0
  template:
    spec:
      restartPolicy: Never
      securityContext:
        runAsNonRoot: true
        runAsUser: 65534
        seccompProfile:
          type: RuntimeDefault
      containers:
        - name: download
          image: docker.io/library/busybox:1.37
          securityContext:
            allowPrivilegeEscalation: false
            capabilities:
              drop: [ALL]
          command: [sh, -c, '{{ if .Values.fail }}echo "model.gguf: FAILED"; exit 2{{ end }}']
---
apiVersion: v1
kind: ConfigMap
metadata:
  name: {{ .Release.Name }}
"#,
        )
        .unwrap();
        let (release, chart) = (settings.release.clone(), chart.display().to_string());
        let namespace = Step::Kube(Kube::Namespace(settings.namespace.clone()));
        Plan(vec![namespace.clone()]).run(&settings).await.unwrap();
        helm_output(&settings, &["install", &release, &chart]).unwrap();
        let upgrade = Plan(vec![
            namespace,
            Step::HelmUpgrade(crate::cluster::helm::helm(
                &settings,
                [
                    "upgrade",
                    &release,
                    &chart,
                    "--rollback-on-failure",
                    "--timeout",
                    "5m",
                    "--set",
                    "fail=true",
                ],
                &settings.namespace,
            )),
        ]);
        let failed = upgrade.run(&settings).await;
        let history = helm_output(&settings, &["history", &release, "-o", "json"]);
        helm_output(&settings, &["uninstall", &release]).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let failed = failed.unwrap_err();
        assert!(
            failed.contains("The download Job failed:\n  model.gguf: FAILED\n"),
            "{failed}"
        );
        let history: Vec<Value> = serde_json::from_str(&history.unwrap()).unwrap();
        let rolled_back = &history.last().unwrap()["description"];
        assert_eq!(rolled_back, "Rollback to 1", "{history:?}");
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_definition_a_helm_release_owns_keeps_its_ownership() {
        let client = test_cluster().await;
        let api: Api<CustomResourceDefinition> = Api::all(client.clone());
        let name = "owneds.test.l8s.lemonade-server.ai";
        let definition: CustomResourceDefinition = serde_json::from_value(serde_json::json!({
            "apiVersion": "apiextensions.k8s.io/v1",
            "kind": "CustomResourceDefinition",
            "metadata": {"name": name},
            "spec": {
                "group": "test.l8s.lemonade-server.ai",
                "names": {"kind": "Owned", "plural": "owneds", "singular": "owned"},
                "scope": "Namespaced",
                "versions": [{"name": "v1", "served": true, "storage": true,
                    "schema": {"openAPIV3Schema": {"type": "object"}}}]
            }
        }))
        .unwrap();
        // As Helm applies the CRD chart at 0.1.0-alpha: server-side, as helm, with the release's ownership.
        let mut owned = definition.clone();
        owned.metadata.labels = Some(
            [
                ("app.kubernetes.io/managed-by".to_owned(), "Helm".to_owned()),
                (CHART_VERSION.to_owned(), "0.1.0-alpha".to_owned()),
            ]
            .into(),
        );
        owned.metadata.annotations = Some(
            [
                (HELM_RELEASE.to_owned(), "lemonnetes-crds".to_owned()),
                ("meta.helm.sh/release-namespace".to_owned(), "lemonade".to_owned()),
            ]
            .into(),
        );
        api.patch(name, &PatchParams::apply("helm").force(), &Patch::Apply(&owned))
            .await
            .unwrap();
        let dir = std::env::temp_dir().join(format!("l8s-test-owned-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("crds.yaml");
        fs::write(&path, serde_json::to_string(&definition).unwrap()).unwrap();
        let chart = dir.join("chart.yaml");
        // As helm show chart prints a chart's metadata.
        let apply = |version: &str| {
            fs::write(
                &chart,
                format!("apiVersion: v2\nname: lemonnetes\nversion: {version}\n"),
            )
            .unwrap();
            Kube::Crds {
                path: path.clone(),
                chart: chart.clone(),
                namespace: "default".to_owned(),
            }
        };
        let same = apply("0.1.0-alpha").run(client.clone()).await;
        let after = api.get(name).await.unwrap();
        let newer = apply("0.2.0-alpha").run(client.clone()).await;
        // A release that owns it, but isn't the CRD chart, which labels each definition with its version.
        let mut foreign = owned.clone();
        foreign.metadata.labels = None;
        api.patch(name, &PatchParams::apply("helm").force(), &Patch::Apply(&foreign))
            .await
            .unwrap();
        let unlabeled = apply("0.1.0-alpha").run(client.clone()).await;
        api.delete(name, &kube::api::DeleteParams::default()).await.unwrap();
        fs::remove_dir_all(&dir).unwrap();
        same.unwrap();
        let release = after.metadata.annotations.unwrap_or_default().remove(HELM_RELEASE);
        assert_eq!(release.as_deref(), Some("lemonnetes-crds"));
        let refused = newer.unwrap_err();
        assert!(
            refused.ends_with("\n  helm upgrade --install lemonnetes-crds oci://ghcr.io/lemonade-sdk/charts/lemonnetes-crds --version 0.2.0-alpha -n lemonade"),
            "{refused}"
        );
        let refused = unlabeled.unwrap_err();
        assert!(
            refused.contains("isn't the CRD chart") && !refused.contains("helm upgrade"),
            "{refused}"
        );
    }

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn the_chart_s_definitions_apply_over_another_manager_s_and_again() {
        let client = test_cluster().await;
        let crds = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/chart/lemonnetes/crds/l8s.yaml");
        let api: Api<CustomResourceDefinition> = Api::all(client.clone());
        let mut users = serde_saphyr::from_multiple::<CustomResourceDefinition>(&fs::read_to_string(&crds).unwrap())
            .unwrap()
            .into_iter()
            .find(|d| d.metadata.name.as_deref() == Some("users.l8s.lemonade-server.ai"))
            .unwrap();
        users.spec.versions[0].additional_printer_columns = None;
        api.patch(
            "users.l8s.lemonade-server.ai",
            &PatchParams::apply("kubectl").force(),
            &Patch::Apply(&users),
        )
        .await
        .unwrap();
        for _ in 0..2 {
            Kube::Crds {
                path: crds.clone(),
                chart: crds.parent().unwrap().parent().unwrap().join("Chart.yaml"),
                namespace: "default".to_owned(),
            }
            .run(client.clone())
            .await
            .unwrap();
        }
        let applied = api.get("users.l8s.lemonade-server.ai").await.unwrap();
        assert!(applied.spec.versions[0].additional_printer_columns.is_some());
        let managers: Vec<String> = applied
            .metadata
            .managed_fields
            .unwrap_or_default()
            .into_iter()
            .filter_map(|m| m.manager)
            .collect();
        assert!(managers.iter().any(|m| m == "helm"), "{managers:?}");
    }

    #[test]
    fn root_steps_come_first_then_every_step_in_order() {
        let mut copy = Run::root(["cat", "/etc/rancher/k3s/k3s.yaml"]);
        copy.stdout = Some(PathBuf::from("/home/user/.config/l8s/kubeconfig"));
        let plan = Plan(vec![
            Step::Run(Run::new(["curl", "-o", "x"])),
            Step::Run(copy),
            Step::Kube(Kube::WaitNode),
        ]);
        assert_eq!(
            plan.to_string(),
            "Steps that need root (each runs through sudo):\n  (umask 077; sudo cat /etc/rancher/k3s/k3s.yaml > /home/user/.config/l8s/kubeconfig)\n\nPlan:\n  [you]   curl -o x\n  [sudo]  (umask 077; sudo cat /etc/rancher/k3s/k3s.yaml > /home/user/.config/l8s/kubeconfig)\n  [kube]  wait for a Node to be Ready, for at most 5 min\n"
        );
        assert!(Plan::default().to_string().contains("  none\n"));
    }
}
