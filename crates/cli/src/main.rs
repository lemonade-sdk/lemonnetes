//! `l8s`: install Lemonnetes, join hosts, and manage its models, people, and keys, over K3s's
//! installer, Helm, and the Kubernetes API.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::todo,
        clippy::unimplemented,
        clippy::dbg_macro,
        clippy::indexing_slicing
    )
)]

/// Prints to standard output, as `print!` does, without its panic: a reader that stops early, as
/// `head` does, has what it wanted, so l8s ends there; any other failure is an error.
macro_rules! out {
    ($($arg:tt)*) => {
        $crate::write_out(format_args!($($arg)*))?
    };
}

/// `out!`, then a new line.
macro_rules! outln {
    () => {
        $crate::write_out(format_args!("\n"))?
    };
    ($($arg:tt)*) => {
        $crate::write_out(format_args!("{}\n", format_args!($($arg)*)))?
    };
}

mod cluster;
mod cmd;
mod config;
mod host;
mod plan;
mod progress;
#[cfg(test)]
mod test_support;

use control::crd::Class;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand};
use control::KeyHash;
use control::crd::{Model, ModelDeployment, Session, User};
use k8s_openapi::jiff::SignedDuration;
use kube::ResourceExt;

use crate::cmd::install::{Options, Os, SeveralHosts};
use crate::cmd::people::KeySecret;
use crate::cmd::status::{Part, Shell};
use crate::cmd::{chat, connect, join, models, node, people, status, uninstall, watch};
use crate::config::{Flags, Settings};
use crate::host::gpu::GpuIsolation;
use crate::host::k3s::Panic;

#[derive(Parser)]
#[command(
    name = "l8s",
    version = config::RELEASE_VERSION.unwrap_or(env!("CARGO_PKG_VERSION")),
    about = "Install Lemonnetes, join hosts, and manage its models, people, and keys",
    after_help = "Each flag overrides its variable, which overrides l8s's config.json, which l8s install writes. l8s env prints L8S_KEY's key, else one l8s key create saved. Set L8S_HELM to use your own Helm 4, for example an approved or offline one."
)]
struct Cli {
    #[command(flatten)]
    global: Global,
    #[command(subcommand)]
    invocation: Invocation,
}

#[derive(Subcommand)]
enum Invocation {
    #[command(flatten)]
    Cluster(Box<Command>),
    #[command(flatten)]
    Text(Text),
}

#[derive(Args)]
struct Global {
    /// The install's namespace [default: config.json's, or lemonade].
    #[arg(long, short = 'n', global = true, display_order = 100, env = "L8S_NAMESPACE")]
    namespace: Option<String>,
    /// The install's Helm release [default: config.json's, or lemonade].
    #[arg(long, global = true, display_order = 100, env = "L8S_RELEASE")]
    release: Option<String>,
    /// The kubeconfig [default: config.json's, or KUBECONFIG's, or ~/.kube/config].
    #[arg(long, global = true, display_order = 100, env = "L8S_KUBECONFIG")]
    kubeconfig: Option<PathBuf>,
    /// The kubeconfig's context [default: config.json's, or its current one].
    #[arg(long, global = true, display_order = 100, env = "L8S_CONTEXT")]
    context: Option<String>,
    /// Print what would change, and change nothing.
    #[arg(long, global = true, display_order = 100)]
    dry_run: bool,
}

#[derive(Args)]
struct ChartArgs {
    /// The chart: deploy/chart/lemonnetes in a clone of the repository, or a released one
    /// [default: config.json's, else this l8s's release's, from ghcr.io].
    #[arg(long, env = "L8S_CHART")]
    chart: Option<String>,
    /// The chart's version, for a released one, which config.json keeps [default: config.json's,
    /// else this l8s's release's].
    #[arg(long, env = "L8S_CHART_VERSION")]
    version: Option<String>,
}

#[derive(Subcommand)]
enum Command {
    /// Install Lemonnetes, with K3s on Linux or Rancher Desktop's Kubernetes on Windows and macOS.
    ///
    /// On Linux, installs K3s, AMD's GPU device plugin, and Lemonnetes; on Windows and macOS,
    /// Lemonnetes in Rancher Desktop, on the CPU.
    #[command(
        after_help = "Examples:\n  l8s install                                  the default model, on the GPU\n  l8s install --cpu --model Qwen3-0.6B-GGUF    a small model, on the CPU\n  l8s install --model Qwen3-0.6B-GGUF --no-k3s on the cluster your kubeconfig reaches"
    )]
    Install {
        #[command(flatten)]
        chart: ChartArgs,
        /// A model from the chart's catalog to serve; give it again for more [default, on a first
        /// install of K3s or Rancher Desktop with no --values: Qwen3-4B-Instruct-2507-GGUF].
        #[arg(long = "model", value_name = "NAME")]
        models: Vec<String>,
        /// Run on the CPU, without the GPU or its device plugin.
        #[arg(long)]
        cpu: bool,
        /// Install on the cluster your kubeconfig reaches, without K3s or Rancher Desktop.
        #[arg(long)]
        no_k3s: bool,
        /// The gateway's image, until a released chart pins it.
        #[arg(long)]
        gateway_image: Option<String>,
        /// The slim Lemonade image, built from deploy/lemonade, until a released chart pins it.
        #[arg(long)]
        lemonade_image: Option<String>,
        /// An image archive for K3s to import as it starts, such as the gateway's from docker
        /// save.
        #[arg(long)]
        image_archive: Option<PathBuf>,
        /// A values file for the chart, as Helm's -f; give it again for more. On an existing
        /// release, l8s only upgrades it with these files, keeping its other settings.
        #[arg(long = "values", value_name = "FILE")]
        values: Vec<PathBuf>,
        /// The name or address other hosts reach this K3s server and its registry at [default:
        /// this host's address on its default route].
        #[arg(long, value_name = "HOST")]
        registry_host: Option<String>,
        /// Run as several hosts from the start, this host the first, so hosts join later with no
        /// pause in serving. It costs: a second copy of the models, in the registry, the
        /// registry's memory, its port, 30050, open to the LAN, and its certificate, which lasts
        /// 825 days, for the CA l8s keeps here to sign again. On an install that runs on one host,
        /// it switches now, with two pauses in serving, after asking.
        #[arg(long)]
        several_hosts: bool,
        /// Switch to several hosts without asking.
        #[arg(long, requires = "several_hosts")]
        yes: bool,
        #[command(flatten)]
        host: HostFlags,
        /// Let an upgrade with --values remove models and engines the release has, which it
        /// otherwise refuses, naming them.
        #[arg(long)]
        allow_removal: bool,
        /// The days the K3s server keeps its API server's audit log. Each day kept takes up to
        /// 0.15 GB of its disk, twice an idle install's 0.076 GB [default: the last install's,
        /// else 14].
        #[arg(long, value_name = "DAYS", value_parser = clap::value_parser!(u32).range(1..=3650))]
        audit_days: Option<u32>,
        #[arg(
            long,
            value_name = "FILE",
            help = "CA certificates, in PEM, that the download and ROCm build Jobs trust besides the public CAs, where a network re-signs HTTPS with its own, as a corporate TLS inspection does; --trust-ca none trusts no more [default on a Mac: the CAs added to its System and login keychains]"
        )]
        trust_ca: Option<PathBuf>,
    },
    /// Uninstall Lemonnetes; on Linux, also the K3s l8s set up, with its models, Users, and keys.
    ///
    /// On a cluster l8s didn't install, or with --keep-k3s, keeps the models, the Users and keys,
    /// and the gateway's certificate for a reinstall. On Linux, where l8s install or l8s join set
    /// up K3s, removes K3s, with all it stored, and the files l8s wrote for it, and puts the
    /// kernel's settings back as they were.
    Uninstall(Uninstall),
    /// On the K3s server, add hosts, trust them for tags, or make join tokens for them.
    #[command(subcommand)]
    Node(NodeCommand),
    /// Join this Linux host to the K3s server's cluster as a K3s agent, with a join token from l8s
    /// node token.
    ///
    /// Every host's Lemonade takes the same two keys, so root on this host will hold the keys to
    /// every host's Lemonade: join only hosts whose owners you'd trust with every label.
    Join(Join),
    /// Show what runs, what isn't ready, and how to fix it.
    ///
    /// Shows the hosts and their GPU memory, Lemonade, the gateway, the download, and each engine
    /// with its requests, and why any isn't ready, and when the gateway's certificate expires; then
    /// each problem found, with its fix, `failing:` first where it fails the status. Exits 0 when
    /// all are ready, 1 when one isn't or the certificate has expired, and 2 when it can't read the
    /// cluster.
    Status,
    /// Browse the chart's catalog, and add and list models.
    #[command(subcommand)]
    Models(ModelsCommand),
    /// Add, list, and remove the people who get keys, with each person's clearance.
    #[command(subcommand)]
    User(UserCommand),
    /// Issue, list, rotate, and close keys, as a member of l8s:operators.
    Key(Key),
    /// Connect a namespace's apps to the gateway, with a key in a Secret.
    ///
    /// Sets restricted Pod Security, gives each new pod the gateway's CA, lets pods reach only the
    /// gateway, cluster DNS, and each other, and keeps a live key in the Secret. Run it again to
    /// renew a key that closed or expired.
    Connect {
        #[command(flatten)]
        request: connect::Request,
        #[command(flatten)]
        operator: Operator,
    },
    /// Ask a model through the gateway, with a key l8s key create saved, and print its answer.
    Chat {
        /// What to ask.
        text: Option<String>,
        /// The model [default: the first the key reaches].
        #[arg(long)]
        model: Option<String>,
        #[arg(
            long,
            help = "Whose key, of those l8s key create saved [default: L8S_KEY's, else the one saved]"
        )]
        user: Option<String>,
        /// List the models the key reaches, and ask nothing.
        #[arg(long, conflicts_with_all = ["text", "model"])]
        list: bool,
        /// The gateway's URL [default: its Service's].
        #[arg(long, env = "L8S_GATEWAY_URL")]
        gateway_url: Option<String>,
    },
    #[command(
        about = "Print OPENAI_BASE_URL, L8S_MCP_URL, OPENAI_API_KEY, and the certificate to trust, for apps",
        after_help = "Examples:\n  eval \"$(l8s env --user alice)\"            in bash, for apps started from it\n  l8s env --user alice | Invoke-Expression    in PowerShell"
    )]
    Env {
        /// The shell to print for [default: powershell on Windows, sh elsewhere].
        #[arg(long, value_enum)]
        shell: Option<Shell>,
        #[arg(
            long,
            help = "Whose key, of those l8s key create saved [default: L8S_KEY's, else the one saved]"
        )]
        user: Option<String>,
        /// The gateway's URL [default: its Service's].
        #[arg(long, env = "L8S_GATEWAY_URL")]
        gateway_url: Option<String>,
        #[arg(
            long,
            help = "The certificate apps trust [default: the gateway's, saved in l8s's directory]. l8s prints its path as L8S_CA, and never reads that variable, so each run saves the gateway's current one"
        )]
        ca: Option<PathBuf>,
    },
    /// Serve the gateway at localhost, through the API server, until interrupted.
    Forward {
        /// The local port [default: the gateway's Service's, which l8s env names].
        #[arg(long)]
        port: Option<u16>,
    },
    // Attributes, not doc comments, since clippy's doc_markdown would take Open WebUI's name for code.
    #[command(
        about = "Chat in the browser: serve Open WebUI at localhost, through the API server, and open it, until interrupted",
        long_about = "Chat in the browser: serve Open WebUI at localhost, through the API server, and open it, until interrupted.\n\nOpen WebUI runs in the cluster once docs/playbooks/connect-apps.md, \"Open WebUI\", installs it, in its own namespace."
    )]
    Open {
        #[arg(
            long,
            value_name = "NAMESPACE",
            default_value = "open-webui",
            help = "Open WebUI's namespace"
        )]
        app_namespace: String,
        /// The local port.
        #[arg(long, default_value_t = 8080)]
        port: u16,
    },
    /// Print a log: Lemonade's, the gateway's, or the model download's.
    Logs {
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
    },
    /// Watch requests through the gateway, engines' slots, and hosts' GPUs, live.
    ///
    /// Shows each request as it starts and ends, from the gateway's audit log, with each engine's
    /// slots, busy and free, and speed, and each host's GPU use and memory.
    ///
    /// Full-screen in a terminal, and compact in one smaller than 100 by 30: f, l, and h show one
    /// person's, label's, or host's requests, p pauses, and q quits. Without a terminal, or with
    /// --plain, prints a line per request as it ends.
    Watch(Watch),
}

/// What a kernel panic does to the host `l8s install` or `l8s join` sets up, and whether its GPUs
/// run one process at a time.
#[derive(Args)]
struct HostFlags {
    /// Hang rather than reboot on a kernel panic or oops, as on a shared machine: K3s's kubelet
    /// sets the kernel to reboot as it starts, and a unit sets it back.
    #[arg(long)]
    no_panic_reboot: bool,
    #[arg(
        long,
        help = "Leave amdgpu's process isolation off on this host's GPUs: engines running at once are faster, but a ROCm engine's GPU local memory reaches other GPU programs running beside it, and a Lemonade given a GPU won't start engines of more than one label here. Removes the udev rule an earlier l8s install or join wrote"
    )]
    no_gpu_isolation: bool,
}

impl HostFlags {
    fn panic(&self) -> Panic {
        if self.no_panic_reboot {
            Panic::Hang
        } else {
            Panic::Reboot
        }
    }

    fn gpu_isolation(&self) -> GpuIsolation {
        if self.no_gpu_isolation {
            GpuIsolation::Off
        } else {
            GpuIsolation::On
        }
    }
}

// Printed from l8s's own commands before reading settings, so a broken config.json can't stop it.
#[derive(Subcommand)]
enum Text {
    /// Print shell completions.
    ///
    /// The .deb and .rpm install them for bash, zsh, and fish; in PowerShell, l8s completions
    /// powershell | Out-String | Invoke-Expression loads them.
    Completions {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Print the manual page.
    ///
    /// In roff, which the .deb and .rpm install as man l8s.
    Man,
}

impl Text {
    fn print(self) -> Result<(), String> {
        // Written to memory first, since clap_complete's generate panics when a write fails.
        let mut text = Vec::new();
        match self {
            Text::Completions { shell } => {
                clap_complete::generate(shell, &mut command(), "l8s", &mut text);
            }
            Text::Man => {
                let mut page = Vec::new();
                clap_mangen::Man::new(command())
                    .render(&mut page)
                    .map_err(|e| format!("writing the manual page: {e}"))?;
                // Each command is in l8s(1) and its --help; no page of its own is installed.
                for line in String::from_utf8_lossy(&page).lines() {
                    let named = line.strip_prefix("l8s\\-").and_then(|rest| rest.strip_suffix("(1)"));
                    let line = named.map_or_else(|| line.to_owned(), |name| format!("\\fBl8s {name}\\fR"));
                    text.extend_from_slice(line.as_bytes());
                    text.push(b'\n');
                }
            }
        }
        write_out(format_args!("{}", String::from_utf8_lossy(&text)))
    }
}

/// Writes `text` to standard output, and flushes it, for `out!`.
fn write_out(text: std::fmt::Arguments) -> Result<(), String> {
    let mut stdout = std::io::stdout().lock();
    match stdout.write_fmt(text).and_then(|()| stdout.flush()) {
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => std::process::exit(0),
        written => written.map_err(|e| format!("printing to standard output: {e}")),
    }
}

#[derive(Args)]
struct Watch {
    /// Print a line per request as it ends, rather than the full screen.
    #[arg(long, conflicts_with = "compact")]
    plain: bool,
    /// Draw the compact screen, for a corner of a video, at any size.
    #[arg(long)]
    compact: bool,
}

impl Watch {
    async fn run(self, settings: &Settings) -> Result<(), String> {
        let look = match (self.plain, self.compact) {
            (true, _) => watch::Look::Plain,
            (false, true) => watch::Look::Compact,
            (false, false) => watch::Look::Screen,
        };
        watch::watch(settings.client(false).await?, settings, look).await
    }
}

#[derive(Args)]
struct Join {
    /// The host's Node name, such as host-2, which can't change once it joins.
    #[arg(long)]
    name: String,
    /// A file holding the join token [default: standard input].
    #[arg(long, value_name = "FILE")]
    token_file: Option<PathBuf>,
    #[command(flatten)]
    host: HostFlags,
}

#[derive(Subcommand)]
enum NodeCommand {
    /// Add a host: print l8s join's command for it, with a token for this one Node, wait for it to
    /// join through it, trust it for the tags given, and serve on it.
    Add {
        /// The new host's Node name.
        name: String,
        /// A tag whose data the host may see; give it again for more. Without one, the host serves
        /// only untagged engines.
        #[arg(long = "trust", value_name = "TAG")]
        trust: Vec<String>,
        /// How long the token works.
        #[arg(long, default_value = "30m", value_parser = join::ttl)]
        ttl: SignedDuration,
    },
    /// Stop serving on a host: the gateway sends it no request from then on, and the upgrade after
    /// removes its Lemonade; its K3s agent stays, for you to remove.
    Remove { name: String },
    /// Admit a host that joined with l8s join, through a token of l8s node token, and serve
    /// untagged engines on it; l8s node add admits the hosts it adds.
    Admit { name: String },
    /// Print a join token for l8s join: K3s's own, bundled with this K3s server's registry, the
    /// registry's CA, and the K3s version the server runs.
    Token {
        /// How long the token works.
        #[arg(long, default_value = "30m", value_parser = join::ttl)]
        ttl: SignedDuration,
    },
}

#[derive(Subcommand)]
enum ModelsCommand {
    /// List the chart's catalog of models, with each one's files' size and the memory an engine
    /// of it takes.
    Catalog {
        #[command(flatten)]
        chart: ChartArgs,
        /// Only models with this label, one of Lemonade's model labels, such as vision,
        /// tool-calling, or embeddings; comma-separated for several, which models must all have.
        #[arg(long, value_delimiter = ',')]
        lemonade_label: Vec<String>,
    },
    /// Show a catalog model's files and pins, and the memory an engine of it takes on the CPU
    /// and on a GPU.
    Show {
        #[command(flatten)]
        chart: ChartArgs,
        name: String,
    },
    /// List the models the install declares and serves, with their engines.
    List {
        #[command(flatten)]
        chart: ChartArgs,
    },
    /// Declare models from the catalog, and download them, as l8s install --values does. Where the
    /// install declares engines, each also gets an engine for --label.
    Add {
        #[command(flatten)]
        chart: ChartArgs,
        #[arg(required = true)]
        names: Vec<String>,
        /// The tags of the keys the new engines serve, comma-separated. None: keys with no tags.
        #[arg(long, value_delimiter = ',', value_parser = people::tag)]
        label: Vec<String>,
    },
}

#[derive(Subcommand)]
enum UserCommand {
    /// Add a person, or change a person's clearance.
    Add {
        name: String,
        /// The tags of data the person may hold, comma-separated. None: public data only.
        #[arg(long, value_delimiter = ',', value_parser = people::tag)]
        clearance: Vec<String>,
    },
    /// List the people who get keys, with each person's clearance.
    List,
    /// Remove a person, and close all of that person's keys.
    Remove { name: String },
}

#[derive(Args)]
struct Uninstall {
    #[command(flatten)]
    removed: Removed,
    #[command(flatten)]
    k3s: UninstallK3s,
    /// Remove the K3s server l8s install installed even while hosts are joined to it as agents.
    #[arg(long)]
    force_agents: bool,
}

/// What `l8s uninstall` does with the K3s server l8s set up on this host.
#[derive(Args)]
struct UninstallK3s {
    /// Keep the K3s l8s install installed, and the files l8s wrote for its kubelet, for what
    /// else runs on it.
    #[arg(long)]
    keep_k3s: bool,
}

/// What `l8s uninstall` removes beyond what it always does.
#[derive(Args)]
struct Removed {
    /// Delete the models' volume too.
    #[arg(long)]
    remove_models: bool,
    /// Delete the gateway's certificate and Lemonnetes's custom resource definitions, with
    /// every User and key on the cluster, every install's, after asking.
    #[arg(long)]
    remove_keys: bool,
    /// Don't ask before removing K3s or, with --remove-keys, every User and key.
    #[arg(long)]
    yes: bool,
}

#[derive(Args)]
struct Key {
    #[command(flatten)]
    operator: Operator,
    #[command(subcommand)]
    command: KeyCommand,
}

/// Who issues keys.
#[derive(Args)]
struct Operator {
    /// The user to act as [default: config.json's, which l8s install records].
    #[arg(long = "as", global = true, value_name = "USER", env = "L8S_AS", display_order = 90)]
    as_user: Option<String>,
    /// A group to act in, such as l8s:operators; give it again for more [default:
    /// config.json's, which l8s install records].
    #[arg(
        long = "as-group",
        global = true,
        display_order = 90,
        value_name = "GROUP",
        env = "L8S_AS_GROUPS",
        value_delimiter = ','
    )]
    as_groups: Vec<String>,
}

#[derive(Subcommand)]
enum KeyCommand {
    #[command(
        after_help = "Examples:\n  l8s key create --user alice                 saved for l8s env and l8s chat\n  l8s key create --user alice --label legal   for legal's engines alone\n  l8s key create --user alice --print         printed once, for a script"
    )]
    /// Issue a key to a User, and save it for l8s env, readable only by you, print it once, or write
    /// it into a Secret: Lemonnetes keeps only its SHA-256.
    Create {
        /// The User's name.
        #[arg(long)]
        user: String,
        /// The tags the key's conversations hold, comma-separated, within the User's clearance.
        /// None: public.
        #[arg(long, value_delimiter = ',', value_parser = people::tag)]
        label: Vec<String>,
        /// What its requests are for, from the first served to the last: interactive, completion,
        /// agent, or background.
        #[arg(long, default_value = "interactive")]
        class: Class,
        /// How long the key works, such as 8h or 30d, up to the install's maximum.
        #[arg(long, default_value = "30d", value_parser = people::lifetime)]
        expires: SignedDuration,
        /// Write the key into this Secret, never printing it; the Secret may exist, but not hold a
        /// live key.
        #[arg(long, value_name = "NAMESPACE/NAME")]
        secret: Option<KeySecret>,
        /// Print the key once, saving nothing, as for a script or another person's computer.
        #[arg(long, conflicts_with = "secret")]
        print: bool,
    },
    /// List the keys issued, by ID.
    List,
    /// Replace a Secret's live key with a new one for the same User, label, and class, then close the old
    /// key.
    ///
    /// Pods that read the old key as they started need a restart.
    Rotate {
        /// The Secret holding the key.
        #[arg(long, value_name = "NAMESPACE/NAME")]
        secret: KeySecret,
        /// How long the new key works, such as 8h or 30d, up to the install's maximum.
        #[arg(long, default_value = "30d", value_parser = people::lifetime)]
        expires: SignedDuration,
    },
    /// Close a key: give its ID from l8s key list, or its first 8 characters or more, or the key on
    /// standard input, never as an argument.
    Close { id: Option<String> },
}

/// l8s's command line, with each global flag shown only where it acts: none on the text commands,
/// no cluster's on join, and no `--dry-run` on commands that only read. clap skips a global flag
/// for a subcommand that has its own of that name, so each gets a hidden copy.
fn command() -> clap::Command {
    let root = Cli::command();
    let hidden = |names: &[&str]| -> Vec<clap::Arg> {
        root.get_arguments()
            .filter(|arg| names.contains(&arg.get_id().as_str()))
            .map(|arg| arg.clone().hide(true))
            .collect()
    };
    let all = hidden(&["namespace", "release", "kubeconfig", "context", "dry_run"]);
    let join = hidden(&["namespace", "release", "context"]);
    let reads = hidden(&["dry_run"]);
    let only_reads = |command: clap::Command, names: &[&str]| {
        names.iter().fold(command, |command, name| {
            command.mut_subcommand(name, |leaf| leaf.args(reads.clone()))
        })
    };
    let root = root
        .mut_subcommand("completions", |c| c.args(all.clone()))
        .mut_subcommand("man", |c| c.args(all))
        .mut_subcommand("join", |c| c.args(join));
    let root = only_reads(root, &["status", "chat", "logs", "watch"]);
    root.mut_subcommand("models", |c| only_reads(c, &["catalog", "show", "list"]))
        .mut_subcommand("user", |c| only_reads(c, &["list"]))
        .mut_subcommand("key", |c| only_reads(c, &["list"]))
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = match Cli::from_arg_matches(&command().get_matches()) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    match run(cli).await {
        Ok(code) => code,
        Err(error) => {
            eprintln!("l8s: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<ExitCode, String> {
    let command = match cli.invocation {
        Invocation::Text(text) => return text.print().map(|()| ExitCode::SUCCESS),
        Invocation::Cluster(command) => *command,
    };
    let Global {
        namespace,
        release,
        kubeconfig,
        context,
        dry_run,
    } = cli.global;
    let base = Flags {
        kubeconfig,
        context,
        namespace,
        release,
        ..Flags::default()
    };
    let settings = Settings::of_process(command.flags(base))?;
    match command {
        Command::Install {
            models,
            cpu,
            no_k3s,
            gateway_image,
            lemonade_image,
            image_archive,
            values,
            registry_host,
            several_hosts,
            yes,
            host,
            allow_removal,
            audit_days,
            trust_ca,
            ..
        } => {
            let started = std::time::Instant::now();
            let installed = Options {
                models,
                cpu,
                no_k3s,
                gateway_image,
                lemonade_image,
                image_archive,
                values,
                registry_host,
                several_hosts: SeveralHosts::of(several_hosts, yes),
                panic: host.panic(),
                gpu_isolation: host.gpu_isolation(),
                allow_removal,
                audit_days,
                trust_ca,
            }
            .run(&settings, dry_run)
            .await;
            let took = started.elapsed();
            if !dry_run && took >= progress::NOTIFY_AFTER {
                let waited = cluster::live::wait(took);
                progress::notify(&if installed.is_ok() {
                    format!("l8s install finished, after {waited}")
                } else {
                    format!("l8s install failed, after {waited}: the terminal says why")
                });
            }
            installed?;
        }
        Command::Uninstall(args) => args.run(&settings, dry_run).await?,
        Command::Node(command) => command.run(&settings, dry_run).await?,
        Command::Join(args) => args.run(&settings, dry_run).await?,
        Command::Status => return status::status(&settings).await,
        Command::Models(command) => command.run(&settings, dry_run).await?,
        Command::User(command) => command.run(&settings, dry_run).await?,
        Command::Key(key) => key.command.run(&settings, dry_run).await?,
        Command::Connect { request, .. } => out!("{}", request.run(&settings, dry_run).await?),
        Command::Chat {
            text,
            model,
            user,
            list,
            ..
        } => chat::chat(&settings, user.as_deref(), model, list, text).await?,
        Command::Env { shell, user, .. } => {
            let shell = shell.unwrap_or(Shell::default_for(Os::this()));
            out!("{}", status::env(&settings, shell, user, dry_run).await?);
        }
        Command::Forward { port } => {
            status::forward(&settings, port, dry_run).await?;
        }
        Command::Open { app_namespace, port } => {
            status::open(&settings, &app_namespace, port, dry_run).await?;
        }
        Command::Logs {
            part,
            follow,
            tail,
            previous,
            host,
        } => {
            let client = settings.client(false).await?;
            status::logs(client, &settings, part, follow, tail, previous, host.as_deref()).await?;
        }
        Command::Watch(args) => args.run(&settings).await?,
    }
    Ok(ExitCode::SUCCESS)
}

impl Command {
    /// `base` with this subcommand's own flags.
    fn flags(&self, mut flags: Flags) -> Flags {
        match self {
            Command::Install { chart, .. }
            | Command::Models(
                ModelsCommand::Catalog { chart, .. }
                | ModelsCommand::Show { chart, .. }
                | ModelsCommand::List { chart }
                | ModelsCommand::Add { chart, .. },
            ) => {
                flags.chart.clone_from(&chart.chart);
                flags.chart_version.clone_from(&chart.version);
            }
            Command::Env { gateway_url, ca, .. } => {
                flags.gateway_url.clone_from(gateway_url);
                flags.ca.clone_from(ca);
            }
            Command::Chat { gateway_url, .. } => flags.gateway_url.clone_from(gateway_url),
            Command::Key(Key { operator, .. }) | Command::Connect { operator, .. } => {
                flags.as_user.clone_from(&operator.as_user);
                flags.as_groups.clone_from(&operator.as_groups);
            }
            _ => {}
        }
        flags
    }
}

impl Uninstall {
    async fn run(self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        uninstall::Options {
            remove_models: self.removed.remove_models,
            keep_k3s: self.k3s.keep_k3s,
            force_agents: self.force_agents,
            keys: if self.removed.remove_keys {
                uninstall::Keys::Remove
            } else {
                uninstall::Keys::Keep
            },
            yes: self.removed.yes,
        }
        .run(settings, dry_run)
        .await
    }
}

impl NodeCommand {
    async fn run(self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        match self {
            NodeCommand::Add { name, trust, ttl } => node::add(settings, &name, &trust, ttl, dry_run).await,
            NodeCommand::Remove { name } => node::remove(settings, &name, dry_run).await,
            NodeCommand::Admit { name } => node::admit_joined(settings, &name, dry_run).await,
            NodeCommand::Token { ttl } => join::node_token(settings, ttl, dry_run).await,
        }
    }
}

impl Join {
    async fn run(self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        join::join(
            settings,
            &self.name,
            self.token_file,
            (self.host.panic(), self.host.gpu_isolation()),
            dry_run,
        )
        .await
    }
}

impl ModelsCommand {
    async fn run(self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        match self {
            ModelsCommand::Catalog { lemonade_label, .. } => out!(
                "{}",
                models::catalog_table(&models::catalog(settings)?, &lemonade_label)
            ),
            ModelsCommand::Show { name, .. } => {
                out!("{}", models::show(&models::catalog(settings)?, &name)?);
            }
            ModelsCommand::List { .. } => {
                let client = settings.client(false).await?;
                out!(
                    "{}\n{}",
                    models::declared_line(&models::release_values(settings)?),
                    people::printed::<Model>(client.clone(), &settings.namespace).await?
                );
                out!(
                    "\n{}",
                    people::printed::<ModelDeployment>(client, &settings.namespace).await?
                );
            }
            ModelsCommand::Add { names, label, .. } => {
                settings.client(false).await?;
                let (plan, note) = models::add_plan(settings, &names, &label)?;
                if let Some(note) = note {
                    eprintln!("l8s: {note}");
                }
                if dry_run {
                    out!("{plan}");
                } else {
                    plan.run(settings).await?;
                }
            }
        }
        Ok(())
    }
}

impl UserCommand {
    async fn run(self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        let client = settings.client(false).await?;
        let namespace = &settings.namespace;
        match self {
            UserCommand::Add { name, clearance } => {
                people::add_user(client, namespace, &name, clearance, dry_run).await
            }
            UserCommand::List => {
                out!("{}", people::printed::<User>(client, namespace).await?);
                Ok(())
            }
            UserCommand::Remove { name } => {
                let saved = settings.keys();
                people::remove_user(client, namespace, &saved, &name, dry_run).await
            }
        }
    }
}

impl KeyCommand {
    async fn run(self, settings: &Settings, dry_run: bool) -> Result<(), String> {
        // Asked before l8s reaches the cluster, so the question comes at once.
        let close = match &self {
            KeyCommand::Close { id: Some(id) } => Some(id.clone()),
            KeyCommand::Close { id: None } => Some(people::key_to_close()?),
            _ => None,
        };
        let client = settings.client(true).await?;
        let namespace = &settings.namespace;
        match self {
            KeyCommand::Create {
                user,
                label,
                class,
                expires,
                secret: Some(target),
                ..
            } => {
                let issuer = people::Issuer {
                    operator: client,
                    own: settings.client(false).await?,
                    namespace: namespace.clone(),
                    dry_run,
                };
                let held = issuer.held(&target).await?;
                if let Some(session) = held.live {
                    return Err(format!(
                        "Secret {target} holds {}'s live key {}: l8s key rotate --secret {target} replaces it",
                        people::holder(&session),
                        session.name_any()
                    ));
                }
                issuer
                    .write(&target, held.secret, &user, label, class, expires)
                    .await
                    .map(drop)
            }
            KeyCommand::Create {
                user,
                label,
                class,
                expires,
                secret: None,
                print,
            } => {
                let issued = people::create_key(client, namespace, &user, label, class, expires, dry_run).await?;
                let expires_at = issued.expires_at;
                if dry_run {
                    eprintln!("Would issue a key to {user}, expiring at {expires_at}; the dry run issued none.");
                } else if print {
                    eprintln!("Issued a key to {user}, expiring at {expires_at}. It's shown only once:");
                    outln!("{}", issued.key);
                } else {
                    let saved = settings.keys();
                    let id = String::from(KeyHash::of(&issued.key));
                    let replaced = people::save_key(&saved, &user, &issued.key)
                        .map_err(|e| format!("{e}: the key {id} was issued, and l8s key close {id} closes it"))?;
                    eprintln!(
                        "Issued a key to {user}, expiring at {expires_at}, saved for l8s env in {}, readable only by you.",
                        saved.join(&user).display()
                    );
                    if let Some(old) = replaced {
                        eprintln!(
                            "It replaces {user}'s saved key {old}, which works until it expires or l8s key close {old} closes it."
                        );
                    }
                }
                Ok(())
            }
            KeyCommand::Rotate {
                secret: target,
                expires,
            } => {
                let issuer = people::Issuer {
                    operator: client,
                    own: settings.client(false).await?,
                    namespace: namespace.clone(),
                    dry_run,
                };
                issuer.rotate(&target, expires).await
            }
            KeyCommand::List => {
                out!("{}", people::printed::<Session>(client, namespace).await?);
                Ok(())
            }
            KeyCommand::Close { .. } => {
                let saved = settings.keys();
                let id = close.ok_or("no key to close")?;
                people::close_key(client, namespace, &saved, id, dry_run).await
            }
        }
    }
}
