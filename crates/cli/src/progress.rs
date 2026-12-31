//! What l8s shows while it waits: on a terminal, one line it redraws with a spinner, how long it
//! has waited, and why; elsewhere, such as in CI's logs, a timestamped line at most every 10 s.

use std::collections::BTreeSet;
use std::io::{IsTerminal, Write as _};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{ContainerStatus, Event, Pod};
use k8s_openapi::jiff::Timestamp;
use kube::api::{ListParams, LogParams};
use kube::{Api, Client};

use crate::cluster::live;
use crate::cmd::install::Os;
use crate::cmd::status::why_not_ready;

/// How often a wait reads the cluster to say why it still waits.
pub const POLL: Duration = Duration::from_secs(3);
/// Off a terminal, the least time between two lines of one wait.
const EVERY: Duration = Duration::from_secs(10);
/// Off a terminal, how long a wait whose reason stays the same goes without a line.
const STILL: Duration = Duration::from_mins(1);
/// How often the line on a terminal turns its spinner.
const TICK: Duration = Duration::from_millis(250);
/// ASCII, which every Windows console font has.
const SPINNER: [char; 4] = ['-', '\\', '|', '/'];

/// What the person types after `prompt` on the terminal, or none off a terminal.
pub fn answer(prompt: &str) -> Result<Option<String>, String> {
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    eprint!("{prompt}");
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
    Ok(Some(answer.trim().to_owned()))
}

/// How long a command runs before l8s says in a notification that it ended, as one you may have
/// left for another window.
pub const NOTIFY_AFTER: Duration = Duration::from_secs(30);

/// On a Mac, with a terminal on standard output, says `text` in a notification from Lemonnetes, as
/// an app does; `text` reaches osascript as an argument, never as script. Any failure is ignored.
pub fn notify(text: &str) {
    if Os::this() != Os::MacOs || !std::io::stdout().is_terminal() {
        return;
    }
    let _ = std::process::Command::new("/usr/bin/osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 1 of argv) with title \"Lemonnetes\"",
            "-e",
            "end run",
            text,
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Once `command`, started at `started`, ran at least `NOTIFY_AFTER`, says in a notification
/// whether it `succeeded`, unless it was a dry run.
pub fn notify_ended(command: &str, started: Instant, succeeded: bool, dry_run: bool) {
    let took = started.elapsed();
    if dry_run || took < NOTIFY_AFTER {
        return;
    }
    let waited = live::wait(took);
    notify(&if succeeded {
        format!("{command} finished, after {waited}")
    } else {
        format!("{command} failed, after {waited}: the terminal says why")
    });
}

/// One thing l8s waits for, shown until `done` or dropped.
#[derive(Clone)]
pub struct Waiting(Arc<Inner>);

struct Inner {
    what: String,
    started: Instant,
    shown: Mutex<Shown>,
    /// The last reason the cluster gave, for an error that says where the wait stood.
    seen: Mutex<Option<String>>,
}

enum Shown {
    /// On a terminal, one line, of `drawn` characters, which a command's first line on standard
    /// output shows where it would draw over sudo's password prompt.
    Line {
        drawn: usize,
        showing: bool,
        frame: usize,
    },
    /// Lines, for a log, to `out`.
    Lines {
        throttle: Throttle,
        out: Box<dyn std::io::Write + Send>,
    },
    Quiet,
}

impl Waiting {
    /// Starts showing `what`, such as `waiting for a Node to be Ready`, on standard error.
    pub fn start(what: impl Into<String>) -> Self {
        Self::on_stderr(what.into(), true)
    }

    /// As `start`, but on a terminal shows nothing until the command whose output passes through
    /// it prints a line on standard output, as a command run through sudo does only once sudo has
    /// its password.
    pub fn after_output(what: impl Into<String>) -> Self {
        Self::on_stderr(what.into(), false)
    }

    fn on_stderr(what: String, showing: bool) -> Self {
        let dumb = std::env::var_os("TERM").is_some_and(|term| term == "dumb");
        if !std::io::stderr().is_terminal() || dumb {
            Self::lines(what, Box::new(std::io::stderr()))
        } else {
            let waiting = Self::new(
                what,
                Shown::Line {
                    drawn: 0,
                    showing,
                    frame: 0,
                },
            );
            let inner = Arc::downgrade(&waiting.0);
            std::thread::spawn(move || tick(&inner));
            waiting
        }
    }

    /// Starts showing `what` in lines, as for a log, to `out`.
    pub fn lines(what: String, out: Box<dyn std::io::Write + Send>) -> Self {
        let throttle = Throttle::default();
        Self::new(what, Shown::Lines { throttle, out })
    }

    fn new(what: String, shown: Shown) -> Self {
        Self(Arc::new(Inner {
            what,
            started: Instant::now(),
            shown: Mutex::new(shown),
            seen: Mutex::new(None),
        }))
    }

    /// Says why it still waits.
    pub fn update(&self, reason: &str) {
        // A reason from a log or an event may hold a carriage return or a newline, which would
        // break the line a terminal redraws.
        let reason: String = reason.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let reason = reason.as_str();
        *lock(&self.0.seen) = Some(reason.to_owned());
        if let Shown::Lines { throttle, out } = &mut *lock(&self.0.shown) {
            let now = Instant::now();
            if throttle.admit(now, reason) {
                let waited = live::wait(now - self.0.started);
                let what = &self.0.what;
                let _ = writeln!(out, "l8s: {} {waited} {what}: {reason}", now_utc());
            }
        }
    }

    /// Prints `line`, which stays, above the line that waits.
    pub fn note(&self, line: &str) {
        match &mut *lock(&self.0.shown) {
            Shown::Lines { out, .. } => {
                let _ = writeln!(out, "l8s: {line}");
            }
            Shown::Quiet => {}
            shown @ Shown::Line { .. } => {
                clear(shown);
                eprintln!("l8s: {line}");
            }
        }
    }

    /// Passes on a line a command printed, above the line that waits, on standard error, as l8s
    /// passes on a step's output, so standard output holds only l8s's own; a line on the command's
    /// standard output shows the wait, as for `after_output`.
    pub fn pass_on(&self, line: &str, stdout: bool) {
        let mut shown = lock(&self.0.shown);
        clear(&mut shown);
        eprintln!("{line}");
        if let Shown::Line { showing, .. } = &mut *shown
            && stdout
        {
            *showing = true;
        }
    }

    /// Whether a line on a terminal shows the wait, so a command's output must pass through
    /// `pass_on`.
    pub fn spins(&self) -> bool {
        matches!(*lock(&self.0.shown), Shown::Line { .. })
    }

    /// The last reason the cluster gave.
    pub fn seen(&self) -> Option<String> {
        lock(&self.0.seen).clone()
    }

    /// Stops showing the wait, and says `said`, such as `a Node is Ready`, with how long it took.
    pub fn done(&self, said: &str) {
        let waited = live::wait(self.0.started.elapsed());
        let mut shown = lock(&self.0.shown);
        match &mut *shown {
            Shown::Lines { out, .. } => {
                let _ = writeln!(out, "l8s: {} {said}, after {waited}", now_utc());
            }
            Shown::Quiet => {}
            Shown::Line { .. } => {
                clear(&mut shown);
                eprintln!("l8s: {said}, after {waited}");
                *shown = Shown::Quiet;
            }
        }
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        clear(&mut lock(&self.shown));
    }
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Clears the line on a terminal, if it shows.
fn clear(shown: &mut Shown) {
    if let Shown::Line { drawn, .. } = shown
        && *drawn > 0
    {
        eprint!("\r{}\r", " ".repeat(*drawn));
        *drawn = 0;
    }
}

/// The terminal's width, read once per wait: on Unix, what `stty size` says of the terminal, which
/// follows a resize, else `COLUMNS`, else 80, as on Windows, where std can't ask the console.
fn width() -> usize {
    #[cfg(unix)]
    let columns = (|| {
        let tty = std::fs::File::open("/dev/tty").ok()?;
        let output = std::process::Command::new("stty")
            .arg("size")
            .stdin(tty)
            .output()
            .ok()?;
        String::from_utf8_lossy(&output.stdout)
            .split_whitespace()
            .nth(1)?
            .parse::<usize>()
            .ok()
    })();
    #[cfg(not(unix))]
    let columns = None;
    columns
        .or_else(|| std::env::var("COLUMNS").ok()?.parse::<usize>().ok())
        .filter(|&c| c > 0)
        .unwrap_or(80)
}

/// Redraws the line of the wait `inner` holds every `TICK`, cut to the terminal's width, until the
/// wait ends.
fn tick(inner: &Weak<Inner>) {
    let width = width().saturating_sub(1);
    loop {
        std::thread::sleep(TICK);
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let text = lock(&inner.seen).clone().unwrap_or_else(|| inner.what.clone());
        let mut shown = lock(&inner.shown);
        let Shown::Line {
            drawn,
            showing: true,
            frame,
        } = &mut *shown
        else {
            continue;
        };
        *frame = (*frame + 1) % SPINNER.len();
        let waited = live::wait(inner.started.elapsed());
        let line: String = format!("{} {waited:>6} {text}", SPINNER.get(*frame).unwrap_or(&'-'))
            .chars()
            .take(width)
            .collect();
        let count = line.chars().count();
        eprint!("\r{line}{}", " ".repeat(drawn.saturating_sub(count)));
        let _ = std::io::stderr().flush();
        *drawn = count;
    }
}

fn now_utc() -> String {
    Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// Off a terminal, which of a wait's reasons get a line: a changed one, at most every 10 s, and
/// the same one again once a minute, so a log shows the wait goes on.
#[derive(Debug, Default)]
pub struct Throttle {
    shown: Option<(Instant, String)>,
}

impl Throttle {
    /// Whether `reason`, at `now`, gets a line.
    pub fn admit(&mut self, now: Instant, reason: &str) -> bool {
        if let Some((at, said)) = &self.shown {
            let since = now.saturating_duration_since(*at);
            if since < EVERY || (said == reason && since < STILL) {
                return false;
            }
        }
        self.shown = Some((now, reason.to_owned()));
        true
    }
}

/// `n` bytes, to a tenth of the largest binary unit under it, such as `1.2 GiB`.
pub fn bytes(n: u64) -> String {
    let units = [(1 << 40, "TiB"), (1 << 30, "GiB"), (1 << 20, "MiB"), (1 << 10, "KiB")];
    match units.into_iter().find(|(size, _)| n >= *size) {
        Some((size, unit)) => {
            let tenths = (u128::from(n) * 10 + u128::from(size) / 2) / u128::from(size);
            format!("{}.{} {unit}", tenths / 10, tenths % 10)
        }
        None => format!("{n} B"),
    }
}

/// `per_second` bytes a second, such as `40.0 MiB/s`.
pub fn rate(per_second: u64) -> String {
    format!("{}/s", bytes(per_second))
}

/// A number Lemonade prints to a tenth, such as `1229.4`, in `unit`s of `size` bytes.
fn lemonade_size(number: &str, size: u64) -> Option<u64> {
    let (whole, tenth) = number.split_once('.').unwrap_or((number, "0"));
    let tenths = whole
        .parse::<u64>()
        .ok()?
        .checked_mul(10)?
        .checked_add(tenth.get(..1)?.parse::<u64>().ok()?)?;
    tenths.checked_mul(size).map(|n| n / 10)
}

/// A size or rate as Lemonade prints it, such as `2.4 GB` or `40.0 MB/s`, in bytes; Lemonade
/// counts its KB, MB, and GB in powers of 1024.
fn lemonade_bytes(text: &str) -> Option<u64> {
    let mut words = text.split_whitespace();
    let (number, unit) = (words.next()?, words.next()?);
    let size = match unit.trim_end_matches("/s") {
        "B" => 1,
        "KB" => 1 << 10,
        "MB" => 1 << 20,
        "GB" => 1 << 30,
        _ => return None,
    };
    lemonade_size(number, size)
}

/// What Lemonade's CLI says in `log`, the download Job's, whose lines, or segments after a
/// carriage return, alternate with Lemonade's server's own log: the model it pulls or the backend
/// it installs, how far along, and the file; or else its last line, such as a failure.
pub fn pull(log: &str) -> Option<String> {
    let mut doing: Option<String> = None;
    let mut total: Option<String> = None;
    let mut file: Option<String> = None;
    let mut progress: Option<String> = None;
    let mut last: Option<String> = None;
    for segment in log
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty() && !server_line(s))
    {
        let started = segment
            .strip_prefix("Pulling model: ")
            .map(|name| format!("downloading {}", name.trim_start_matches("user.")))
            .or_else(|| {
                segment
                    .strip_prefix("Installing backend: ")
                    .map(|name| format!("installing backend {name}"))
            });
        if let Some(started) = started {
            (doing, total, file, progress, last) = (Some(started), None, None, None, None);
        } else if let Some(rest) = segment.strip_prefix("Total: ")
            && let Some((size, files)) = rest.split_once(", ")
        {
            // Lemonade's GB, to a tenth, counts in powers of 1024.
            total = (files != "1 files").then(|| format!("{} in all", size.replace(" GB", " GiB")));
            last = None;
        } else if let Some(rest) = segment.strip_prefix('[')
            && let Some((counts, name)) = rest.split_once("] ")
            && let Some((index, count)) = counts.split_once('/')
            && index.parse::<u64>().is_ok()
            && count.parse::<u64>().is_ok()
        {
            let already = name.ends_with("(already downloaded)");
            let mut said = name.split(" (").next().unwrap_or(name).to_owned();
            if count != "1" {
                said = format!("file {index} of {count}, {said}");
            }
            if already {
                said.push_str(", already downloaded");
            }
            (file, progress, last) = (Some(said), None, None);
        } else if let Some(rest) = segment.strip_prefix("Progress: ")
            && let Some((percent, rest)) = rest.split_once("% (")
            && let Ok(percent) = percent.parse::<u64>()
            && let Some((sizes, speed)) = rest.split_once(')')
            && let Some((done, size)) = sizes.trim_end_matches(" MB").split_once('/')
            && let (Some(done), Some(size)) = (lemonade_size(done, 1 << 20), lemonade_size(size, 1 << 20))
        {
            let speed = lemonade_bytes(speed).map_or(String::new(), |s| format!(" at {}", rate(s)));
            progress = Some(format!("{} of {} ({percent}%){speed}", bytes(done), bytes(size)));
            last = None;
        } else if let Some(name) = segment.strip_prefix("Model pulled successfully: ") {
            last = Some(format!("downloaded {}", name.trim_start_matches("user.")));
        } else if let Some(name) = segment.strip_prefix("Backend installed successfully: ") {
            last = Some(format!("installed backend {name}"));
        } else {
            last = Some(segment.to_owned());
        }
    }
    if last.is_some() {
        return last;
    }
    let parts: Vec<String> = [progress, file, total].into_iter().flatten().collect();
    match doing {
        Some(doing) => Some(std::iter::once(doing).chain(parts).collect::<Vec<_>>().join(", ")),
        // A log's tail may start past the pull's first lines, in its percents.
        None if !parts.is_empty() => Some(format!("downloading {}", parts.join(", "))),
        None => None,
    }
}

/// What Lemonade said of the failure in `log`, the download Job's, which l8s's last line then names:
/// its CLI's lines, and its server's errors, since the pull or backend install that failed began,
/// without the download's percents or what l8s's line ends with already, at most the last 5.
pub fn lemonade_errors(log: &str) -> Vec<String> {
    let segments: Vec<&str> = log
        .split(['\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let Some(end) = segments.iter().rposition(|s| s.starts_with("l8s: ")) else {
        return Vec::new();
    };
    let before = segments.get(..end).unwrap_or_default();
    // A reason the chart already put in l8s's line, as for an engine's install, isn't said twice.
    let l8s_line = segments.get(end).copied().unwrap_or_default();
    let start = before
        .iter()
        .rposition(|s| s.starts_with("Pulling model: ") || s.starts_with("Installing backend: "))
        .map_or(0, |i| i + 1);
    let said: Vec<String> = before
        .get(start..)
        .unwrap_or_default()
        .iter()
        .filter(|s| {
            let progress = s.starts_with("Progress: ") || s.starts_with("Total: ") || s.starts_with('[');
            let l8s = s.starts_with("l8s: ") || s.ends_with(": FAILED");
            let new = !l8s_line.ends_with(**s);
            if server_line(s) {
                s.contains("[Error]") && new
            } else {
                !progress && !l8s && new
            }
        })
        .map(|s| (*s).to_owned())
        .collect();
    said.get(said.len().saturating_sub(5)..).unwrap_or_default().to_vec()
}

/// Whether `segment` of the download's log is a line of Lemonade's server, which starts with a
/// timestamp, such as `2026-12-16 17:40:23.231 [Info]`, or as its libwebsockets writes them,
/// `[2026/12/16 17:47:21:5716] W:`.
fn server_line(segment: &str) -> bool {
    (segment.starts_with(|c: char| c.is_ascii_digit()) && segment.get(23..25) == Some(" ["))
        || (segment.starts_with('[') && segment.get(5..6) == Some("/"))
}

/// Why `pod` isn't ready, with its newest event where that says more, such as an image's pull.
pub async fn pod_state(client: &Client, pod: &Pod) -> Option<String> {
    let why = why_not_ready(pod)?;
    let name = pod.metadata.name.as_deref()?;
    let events: Api<Event> = Api::namespaced(client.clone(), pod.metadata.namespace.as_deref()?);
    let newest = events
        .list(&ListParams::default().fields(&format!("involvedObject.name={name}")))
        .await
        .ok()
        .and_then(|listed| {
            listed.items.into_iter().max_by_key(|e| {
                e.last_timestamp
                    .as_ref()
                    .map(|t| t.0)
                    .or(e.event_time.as_ref().map(|t| t.0))
            })
        })
        .filter(|e| e.reason.as_deref() == Some("Pulling") || e.type_.as_deref() == Some("Warning"))
        .and_then(|e| e.message);
    Some(match newest {
        Some(message) => format!("pod {name}: {why}; {message}"),
        None => format!("pod {name}: {why}"),
    })
}

/// The pods of `release` in `namespace`.
async fn release_pods(pods: &Api<Pod>, release: &str) -> Option<Vec<Pod>> {
    let selector = format!("app.kubernetes.io/name=l8s,app.kubernetes.io/instance={release}");
    Some(pods.list(&ListParams::default().labels(&selector)).await.ok()?.items)
}

/// The names of the pods of `release` in `namespace` that have ended, such as an earlier upgrade's
/// failed download, which say nothing of the next.
pub async fn ended_pods(client: &Client, namespace: &str, release: &str) -> BTreeSet<String> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    release_pods(&pods, release)
        .await
        .unwrap_or_default()
        .into_iter()
        .filter(|pod| {
            pod.status
                .as_ref()
                .and_then(|s| s.phase.as_deref())
                .is_some_and(|phase| phase == "Succeeded" || phase == "Failed")
        })
        .filter_map(|pod| pod.metadata.name)
        .collect()
}

/// Which of a Job's tries its newest pod is, as the `pods` it made so far count them, of the
/// `backoff_limit` and one Kubernetes makes before the Job fails, which Kubernetes takes as 6
/// when unset.
fn tries_text(pods: usize, backoff_limit: Option<i32>) -> String {
    let most = backoff_limit.unwrap_or(6).saturating_add(1);
    format!(" (try {pods} of {most}, after which Helm stops)")
}

/// What the pods of `release` in `namespace` do while Helm runs its hooks, past those `ended`
/// before: the newest Job's pod first, with what its log says, such as Lemonade's pull in the
/// download's, or why it failed, else why a pod isn't ready.
pub async fn release_state(
    client: &Client,
    namespace: &str,
    release: &str,
    ended: &BTreeSet<String>,
) -> Option<String> {
    let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
    let listed: Vec<Pod> = release_pods(&pods, release)
        .await?
        .into_iter()
        .filter(|pod| pod.metadata.name.as_ref().is_none_or(|name| !ended.contains(name)))
        .collect();
    let job = |pod: &Pod| {
        let labels = pod.metadata.labels.as_ref()?;
        labels
            .get("batch.kubernetes.io/job-name")
            .or_else(|| labels.get("job-name"))
            .cloned()
    };
    let phase = |pod: &Pod| pod.status.as_ref().and_then(|s| s.phase.clone());
    let newest_job = listed
        .iter()
        .filter(|pod| job(pod).is_some())
        .filter(|pod| phase(pod).as_deref() != Some("Succeeded"))
        .max_by_key(|pod| pod.metadata.creation_timestamp.as_ref().map(|t| t.0));
    if let Some(pod) = newest_job {
        let name = job(pod).unwrap_or_default();
        // Once a try failed, which try this is, so a failure Kubernetes tries again reads as one of
        // a bounded few, not a loop.
        let of_job: Vec<&Pod> = listed
            .iter()
            .filter(|p| job(p).as_deref() == Some(name.as_str()))
            .collect();
        let failed = of_job.iter().any(|p| phase(p).as_deref() == Some("Failed"));
        let tries = if failed {
            let limit = Api::<Job>::namespaced(client.clone(), namespace)
                .get_opt(&name)
                .await
                .ok()
                .flatten()
                .and_then(|j| j.spec?.backoff_limit);
            tries_text(of_job.len(), limit)
        } else {
            String::new()
        };
        // The container that runs, else the one that failed.
        let speaking = pod.status.as_ref().and_then(|status| {
            let mut containers = status
                .init_container_statuses
                .iter()
                .flatten()
                .chain(status.container_statuses.iter().flatten());
            let state = |c: &&ContainerStatus| c.state.clone().unwrap_or_default();
            containers
                .clone()
                .find(|c| state(c).running.is_some())
                .or_else(|| containers.find(|c| state(c).terminated.is_some_and(|t| t.exit_code != 0)))
                .map(|c| c.name.clone())
        });
        let Some(container) = speaking else {
            return Some(format!("Job {name}, {}{tries}", pod_state(client, pod).await?));
        };
        // The download's own log names what it does; another Job's line needs the Job's name.
        let download = container == "download";
        let log = pods
            .logs(
                pod.metadata.name.as_deref()?,
                &LogParams {
                    container: Some(container),
                    tail_lines: Some(300),
                    ..LogParams::default()
                },
            )
            .await
            .unwrap_or_default();
        return Some(match pull(&log) {
            Some(said) if download => format!("{said}{tries}"),
            Some(said) => format!("Job {name}: {said}{tries}"),
            None => format!("Job {name} runs{tries}"),
        });
    }
    for pod in &listed {
        if let Some(state) = pod_state(client, pod).await {
            return Some(state);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_cluster;

    #[tokio::test(flavor = "current_thread")]
    #[ignore = "needs a test cluster in L8S_KUBECONFIG"]
    async fn a_release_s_job_reads_as_its_pod_s_reason_unless_it_ended_before() {
        use k8s_openapi::api::core::v1::Namespace;
        use kube::api::{DeleteParams, Patch, PatchParams};

        let client = test_cluster().await;
        let namespace = "l8s-progress-test-release";
        let apply = PatchParams::apply("l8s-progress-test").force();
        let ns: Namespace = serde_json::from_value(serde_json::json!({"metadata": {"name": namespace}})).unwrap();
        Api::<Namespace>::all(client.clone())
            .patch(namespace, &apply, &Patch::Apply(&ns))
            .await
            .unwrap();
        // An image that doesn't exist, as a mistyped values file's would.
        let job: Job = serde_json::from_value(serde_json::json!({
            "apiVersion": "batch/v1",
            "kind": "Job",
            "metadata": {"name": "narrate-download"},
            "spec": {
                "backoffLimit": 0,
                "template": {
                    "metadata": {"labels": {"app.kubernetes.io/name": "l8s", "app.kubernetes.io/instance": "narrate"}},
                    "spec": {
                        "restartPolicy": "Never",
                        "containers": [{"name": "download", "image": "registry.k8s.io/pause:l8s-no-such-tag"}]
                    }
                }
            }
        }))
        .unwrap();
        Api::<Job>::namespaced(client.clone(), namespace)
            .patch("narrate-download", &apply, &Patch::Apply(&job))
            .await
            .unwrap();
        let started = Instant::now();
        let mut said = None;
        while started.elapsed() < Duration::from_secs(90) {
            said = release_state(&client, namespace, "narrate", &BTreeSet::new()).await;
            if said
                .as_deref()
                .is_some_and(|s| s.contains("Failed to pull image") || s.contains("Back-off pulling image"))
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        let pods: Api<Pod> = Api::namespaced(client.clone(), namespace);
        let pod = pods
            .list(&ListParams::default().labels("app.kubernetes.io/instance=narrate"))
            .await
            .unwrap()
            .items
            .into_iter()
            .next()
            .and_then(|p| p.metadata.name)
            .unwrap();
        let ended = release_state(&client, namespace, "narrate", &BTreeSet::from([pod.clone()])).await;
        Api::<Namespace>::all(client)
            .delete(namespace, &DeleteParams::default())
            .await
            .unwrap();
        let said = said.unwrap();
        assert!(
            said.starts_with(&format!("Job narrate-download, pod {pod}: download ")),
            "{said}"
        );
        assert!(
            said.contains("ErrImagePull") || said.contains("ImagePullBackOff"),
            "{said}"
        );
        // The container's waiting message, or the kubelet's newest warning, names the image.
        assert!(
            said.contains("pulling image \"registry.k8s.io/pause:l8s-no-such-tag\"")
                || said.contains("pull image \"registry.k8s.io/pause:l8s-no-such-tag\""),
            "{said}"
        );
        assert_eq!(ended, None);
    }

    #[test]
    fn sizes_and_rates_read_in_binary_units_to_a_tenth() {
        assert_eq!(bytes(0), "0 B");
        assert_eq!(bytes(1023), "1023 B");
        assert_eq!(bytes(1024), "1.0 KiB");
        assert_eq!(bytes(1536), "1.5 KiB");
        assert_eq!(bytes(40 << 20), "40.0 MiB");
        assert_eq!(bytes(1_288_490_189), "1.2 GiB");
        assert_eq!(bytes((1 << 30) - 1), "1024.0 MiB");
        assert_eq!(bytes(3 << 40), "3.0 TiB");
        assert_eq!(bytes(u64::MAX), "16777216.0 TiB");
        assert_eq!(rate(42_000_000), "40.1 MiB/s");
        assert_eq!(rate(512), "512 B/s");
    }

    #[test]
    fn off_a_terminal_a_wait_says_a_change_at_most_every_10_s_and_the_same_once_a_minute() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut throttle = Throttle::default();
        assert!(throttle.admit(at(0), "pulling image"));
        assert!(!throttle.admit(at(3), "pulling image"));
        assert!(!throttle.admit(at(9), "lemonade is starting"));
        assert!(throttle.admit(at(10), "lemonade is starting"));
        assert!(!throttle.admit(at(30), "lemonade is starting"));
        assert!(!throttle.admit(at(69), "lemonade is starting"));
        assert!(throttle.admit(at(70), "lemonade is starting"));
        assert!(throttle.admit(at(80), "downloading"));
    }

    /// Part of a real download Job's log, of the chart's download script in Lemonade's image.
    const LOG: &str = include_str!("../tests/fixtures/download-log.txt");

    fn upto(line: &str) -> &'static str {
        let end = LOG.find(line).unwrap() + line.len();
        &LOG[..end]
    }

    #[test]
    fn a_download_s_log_reads_as_its_model_how_far_along_and_its_file() {
        let said = |text: &str| Some(text.to_owned());
        assert_eq!(
            pull(upto("[1/1] llama-b12973-bin-ubuntu-x64.tar.gz")),
            said("installing backend llamacpp:cpu, llama-b12973-bin-ubuntu-x64.tar.gz")
        );
        assert_eq!(
            pull(upto("[1/1] nomic-embed-text-v1.Q4_K_S.gguf (74.5 MB)")),
            said("downloading nomic-embed-text-v1-GGUF, nomic-embed-text-v1.Q4_K_S.gguf")
        );
        let at_44 = upto("Progress: 44% (32.8/74.5 MB) 3.1 MB/s");
        let want = said(
            "downloading nomic-embed-text-v1-GGUF, 32.8 MiB of 74.5 MiB (44%) at 3.1 MiB/s, nomic-embed-text-v1.Q4_K_S.gguf",
        );
        assert_eq!(pull(at_44), want);
        // As Lemonade writes it, each percent after a carriage return, before the chart makes them lines.
        let (lines, percents) = at_44.split_once("\n\n").unwrap();
        assert_eq!(pull(&format!("{lines}\n{}", percents.replace('\n', "\r"))), want);
        // A log's tail that starts in the percents still says how far along.
        let tail = &at_44[at_44.find("  Progress: 43%").unwrap()..];
        assert_eq!(pull(tail), said("downloading 32.8 MiB of 74.5 MiB (44%) at 3.1 MiB/s"));
        // The server's lines after the file say nothing of the pull's progress.
        assert!(
            pull(upto("Loading \"user_models.json\""))
                .unwrap()
                .contains("73.7 MiB of 74.5 MiB (99%)")
        );
        assert_eq!(pull(LOG), said("downloaded nomic-embed-text-v1-GGUF"));
        let failed = include_str!("../tests/fixtures/download-log-failed.txt");
        assert_eq!(
            pull(failed),
            said(
                "l8s: user.Missing-GGUF didn't import, for the reason Lemonade gives above. Check its entry in models (see Declare models in the playbook)."
            )
        );
        let pulling = &failed[..failed.find("2026-12-16 17:47:22.945").unwrap()];
        assert_eq!(pull(pulling), said("downloading Missing-GGUF"));
        let several =
            "Pulling model: user.Qwen3-1.7B-GGUF\nTotal: 1.0 GB, 2 files\n[1/2] Qwen3-1.7B-Q4_0.gguf (1007.8 MB)\n";
        assert_eq!(
            pull(several),
            said("downloading Qwen3-1.7B-GGUF, file 1 of 2, Qwen3-1.7B-Q4_0.gguf, 1.0 GiB in all")
        );
        assert_eq!(pull(""), None);
    }

    #[test]
    fn a_failed_download_gives_lemonade_s_own_reason_above_l8s_s_line() {
        let failed = include_str!("../tests/fixtures/download-log-failed.txt");
        assert_eq!(
            lemonade_errors(failed),
            ["Error pulling model: Hugging Face repository not found or not accessible: lemonade-sdk/l8s-no-such-model-GGUF"]
        );
        let engine = "Installing backend: llamacpp:cpu\n[1/1] llama-b13171-bin-ubuntu-arm64.tar.gz\n  Progress: 50% (1.0/2.0 MB) 1.0 MB/s\r\
            2026-12-31 18:08:12.001 [Info] (Server) Installing llamacpp:cpu\n\
            2026-12-31 18:08:12.002 [Error] (BackendManager) Failed to extract llama-b13171-bin-ubuntu-arm64.tar.gz\n\
            Error: Failed to install backend llamacpp:cpu\n\
            l8s: Lemonade didn't install llamacpp's build cpu\n";
        assert_eq!(
            lemonade_errors(engine),
            [
                "2026-12-31 18:08:12.002 [Error] (BackendManager) Failed to extract llama-b13171-bin-ubuntu-arm64.tar.gz",
                "Error: Failed to install backend llamacpp:cpu"
            ]
        );
        // The chart's l8s line may end with Lemonade's last line, its reason, already.
        let joined = engine.replace(
            "build cpu\n",
            "build cpu: Error: Failed to install backend llamacpp:cpu\n",
        );
        assert_eq!(lemonade_errors(&joined).len(), 1);
        assert!(lemonade_errors("Pulling model: user.Qwen3-0.6B-GGUF\n").is_empty());
    }

    #[test]
    fn a_job_s_try_is_counted_against_its_backoff_limit() {
        assert_eq!(tries_text(2, Some(2)), " (try 2 of 3, after which Helm stops)");
        assert_eq!(tries_text(1, None), " (try 1 of 7, after which Helm stops)");
    }
}
