//! `l8s watch`: each request through the gateway as it starts and ends, from its audit lines, with
//! each engine's slots and each host's GPU memory, as `l8s status` reads them; full-screen in a
//! terminal, or one line per event without one.

mod screen;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::IsTerminal;
use std::time::Duration;

use control::crd::{Model, ModelDeployment, User};
use futures::{AsyncBufReadExt, TryStreamExt};
use k8s_openapi::api::core::v1::{Node, Pod};
use k8s_openapi::jiff::Timestamp;
use k8s_openapi::jiff::tz::TimeZone;
use kube::api::{ListParams, LogParams};
use kube::{Api, Client, ResourceExt};
use serde::Deserialize;
use tokio::sync::{mpsc, oneshot};

use crate::cluster::live::{self, Card, Lemonade, Queue, Speed};
use crate::cmd::status;
use crate::config::Settings;

/// How often the hosts, engines, and people are read again.
const REFRESH: Duration = Duration::from_secs(2);

/// How often the screen is drawn, which moves the requests in flight along.
const FRAME: Duration = Duration::from_millis(150);

/// The requests kept: the oldest that ended dropped first, so one still running keeps its start.
const KEPT: usize = 500;

/// The samples each host's sparkline keeps, one a refresh.
const SAMPLES: usize = 120;

/// How far back from a pod's newest line its lines are kept, to drop when its log is followed again:
/// that starts at the whole second, as the API server takes `sinceTime`.
const REPLAYED: Duration = Duration::from_secs(2);

/// One line of the gateway's JSON log; only its audit lines and its start are read.
#[derive(Deserialize)]
struct Logged {
    timestamp: Timestamp,
    target: String,
    fields: Fields,
}

/// The fields of an audit line the trace shows, which carry no content and no key; people come by
/// their User's UID.
#[derive(Deserialize)]
struct Fields {
    message: Option<String>,
    #[serde(rename = "l8s.action")]
    action: Option<String>,
    #[serde(rename = "l8s.decision")]
    decision: Option<String>,
    #[serde(rename = "l8s.reason")]
    denial: Option<String>,
    #[serde(rename = "user.id")]
    user: Option<String>,
    #[serde(rename = "mcp.session.id")]
    mcp_session: Option<String>,
    #[serde(rename = "jsonrpc.request.id")]
    call: Option<String>,
    #[serde(rename = "l8s.label")]
    label: Option<String>,
    #[serde(rename = "l8s.class")]
    class: Option<String>,
    #[serde(rename = "l8s.request")]
    request: Option<u64>,
    #[serde(rename = "gen_ai.request.model")]
    model: Option<String>,
    #[serde(rename = "l8s.deployment")]
    engine: Option<String>,
    #[serde(rename = "k8s.node.name")]
    host: Option<String>,
    #[serde(rename = "gen_ai.tool.name")]
    tool: Option<String>,
    #[serde(rename = "l8s.answer")]
    answer: Option<String>,
    #[serde(rename = "error.type")]
    error: Option<String>,
}

/// What a request asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// A model by its served name, or none, for automatic routing.
    Model(Option<String>),
    /// The list of models.
    Models,
    /// A tool, by its Tool's name, through `/mcp`.
    Tool(String),
    /// A tool call turned away for its key's calls running, whose decision has no line with its
    /// MCP session and JSON-RPC id.
    Unmatched,
    /// The list of tools.
    Tools,
}

/// How a request ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Its answer went to its client.
    Completed,
    /// Its engine answered, and the gateway held the answer back, for this reason.
    Withheld(String),
    /// Its answer went out as it streamed, and the gateway refused it as it ended, for this reason,
    /// as for a key closed while it streamed.
    Delivered(String),
    /// Its engine, or its client, ended it, with the kind of error the engine reported, if any.
    Failed(Option<String>),
    /// Refused, for this reason's code.
    Refused(String),
    /// A tool call let through.
    Allowed,
    /// Its gateway pod stopped before it ended.
    Lost,
}

/// One request, from its audit lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pod: String,
    request: Option<u64>,
    /// When it opened, unless it never did, or the watch began after.
    opened: Option<Timestamp>,
    user: Option<String>,
    /// A tool call's MCP session and JSON-RPC id, once its line names both.
    call: Option<(String, String)>,
    label: Option<String>,
    /// The class it's served as.
    class: Option<String>,
    asked: Asked,
    engine: Option<String>,
    host: Option<String>,
    /// Why its engine was refused it, once it had opened.
    denied: Option<String>,
    ended: Option<(Timestamp, Outcome)>,
    /// Whether a refresh has counted it among its host's ended requests.
    sampled: bool,
}

impl Row {
    fn new(pod: &str, at: Timestamp, fields: &Fields, asked: Asked) -> Self {
        Self {
            pod: pod.to_owned(),
            request: fields.request,
            opened: Some(at),
            user: fields.user.clone(),
            call: fields.mcp_session.clone().zip(fields.call.clone()),
            label: fields.label.clone(),
            class: fields.class.clone(),
            asked,
            engine: fields.engine.clone(),
            host: fields.host.clone(),
            denied: None,
            ended: None,
            sampled: false,
        }
    }

    fn settled(mut self, at: Timestamp, outcome: Outcome) -> Self {
        self.ended = Some((at, outcome));
        self
    }

    /// Who sent it, by name, or by the start of the UID of a User since removed.
    fn person(&self, people: &BTreeMap<String, String>) -> String {
        match &self.user {
            Some(uid) => people
                .get(uid)
                .cloned()
                .unwrap_or_else(|| format!("user {}", uid.get(..8).unwrap_or(uid))),
            None => "?".to_owned(),
        }
    }

    /// The tags of its key, or public for none.
    fn tags(&self) -> Option<&str> {
        self.label
            .as_deref()
            .map(|label| if label.is_empty() { "public" } else { label })
    }

    fn took(&self) -> Option<Duration> {
        let (ended, _) = self.ended.as_ref()?;
        let took = ended.duration_since(self.opened?);
        Duration::try_from(took).ok()
    }

    /// How it ended, in words.
    fn outcome(&self) -> Option<String> {
        let (_, outcome) = self.ended.as_ref()?;
        let took = self
            .took()
            .map_or_else(String::new, |took| format!(" in {}", live::wait(took)));
        Some(match outcome {
            Outcome::Completed => format!("completed{took}"),
            Outcome::Withheld(reason) => format!("answer withheld: {}", words(reason)),
            Outcome::Delivered(reason) => format!("answer sent, then refused: {}", words(reason)),
            Outcome::Failed(error) => match (&self.denied, error) {
                (Some(denied), _) => format!("refused: {}", words(denied)),
                (None, Some(error)) => format!("failed{took}: {error}"),
                (None, None) => format!("failed{took}"),
            },
            Outcome::Refused(reason) => format!("refused: {}", words(reason)),
            Outcome::Allowed => "allowed".to_owned(),
            Outcome::Lost => "lost: its gateway pod stopped".to_owned(),
        })
    }

    fn asked(&self) -> String {
        match &self.asked {
            Asked::Model(Some(model)) => model.clone(),
            Asked::Model(None) if self.opened.is_none() => "a request".to_owned(),
            Asked::Model(None) => "any model".to_owned(),
            Asked::Models => "the models".to_owned(),
            Asked::Tool(tool) => format!("tool {tool}"),
            Asked::Unmatched => "an unmatched tool call".to_owned(),
            Asked::Tools => "the tools".to_owned(),
        }
    }

    /// The line `l8s watch --plain` prints once it ends.
    pub fn plain(&self, people: &BTreeMap<String, String>, zone: &TimeZone) -> String {
        let at = self.ended.as_ref().map_or_else(
            || "?".to_owned(),
            |(at, _)| at.to_zoned(zone.clone()).strftime("%H:%M:%S").to_string(),
        );
        let route = match (&self.engine, &self.host) {
            (Some(engine), Some(host)) => format!(" -> {engine}@{host}"),
            (Some(engine), None) => format!(" -> {engine}"),
            (None, _) => String::new(),
        };
        [
            Some(at),
            Some(self.person(people)),
            self.tags().map(str::to_owned),
            self.class.clone(),
            Some(self.asked() + &route),
            self.outcome(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join("  ")
    }
}

/// A refusal's code in words, as a person reads it: keys by what people call them.
fn words(code: &str) -> String {
    match code {
        "session_closed" => "closed key".to_owned(),
        "session_expired" => "expired key".to_owned(),
        "user_revoked" => "the key's person was removed".to_owned(),
        "no_deployment_for_label" => "no engine at the key's tags".to_owned(),
        "label_exceeds_clearance" => "the key's tags pass its person's clearance".to_owned(),
        code => code.replace('_', " "),
    }
}

/// The requests the gateway's audit lines tell of, newest last.
#[derive(Debug, Clone, Default)]
pub struct Trace {
    rows: VecDeque<Row>,
    /// Each pod's latest lines, by time and text, so a log followed again skips what it showed.
    seen: BTreeMap<String, BTreeSet<(Timestamp, String)>>,
    /// Each pod's newest line's time at the last refresh: its tool calls still open from before
    /// then were let through.
    shown: BTreeMap<String, Timestamp>,
}

impl Trace {
    /// Takes one line of `pod`'s log, and returns the requests it ended: the one an audit line
    /// ends, or, once the gateway in `pod` starts again, each its last run left open.
    pub fn take(&mut self, pod: &str, text: &str) -> Vec<Row> {
        let Ok(logged) = serde_json::from_str::<Logged>(text) else {
            return Vec::new();
        };
        let seen = self.seen.entry(pod.to_owned()).or_default();
        if !seen.insert((logged.timestamp, text.to_owned())) {
            return Vec::new();
        }
        if let Some(&(newest, _)) = seen.last()
            && let Ok(oldest) = newest.saturating_sub(REPLAYED)
        {
            *seen = seen.split_off(&(oldest, String::new()));
        }
        if logged.target == "l8s_gateway" && logged.fields.message.as_deref() == Some("serving") {
            return self.lose(|other| other == pod, logged.timestamp);
        }
        self.decide(pod, &logged).into_iter().collect()
    }

    /// The request `logged`, a line of `pod`'s log, ended, if it ended one.
    fn decide(&mut self, pod: &str, logged: &Logged) -> Option<Row> {
        let at = logged.timestamp;
        let fields = &logged.fields;
        if logged.target != "audit" {
            return None;
        }
        let forbidden = fields.decision.as_deref() == Some("forbid");
        let refused = || Outcome::Refused(fields.denial.clone().unwrap_or_default());
        match fields.action.as_deref()? {
            "request_opened" if forbidden => {
                let row = Row::new(pod, at, fields, Asked::Model(fields.model.clone()));
                Some(self.push(row.settled(at, refused())))
            }
            "request_opened" => {
                self.push(Row::new(
                    pod,
                    at,
                    fields,
                    Asked::Model(fields.model.clone()),
                ));
                None
            }
            "granted" => {
                let row = self.open(pod, at, fields)?;
                row.engine.clone_from(&fields.engine);
                if fields.host.is_some() {
                    row.host.clone_from(&fields.host);
                }
                if let Some(model) = &fields.model {
                    row.asked = Asked::Model(Some(model.clone()));
                }
                row.denied = if forbidden {
                    fields.denial.clone()
                } else {
                    None
                };
                None
            }
            "request_completed" => {
                let denial = || fields.denial.clone().unwrap_or_default();
                let outcome = match fields.answer.as_deref() {
                    Some("withheld") => Outcome::Withheld(denial()),
                    _ if forbidden => Outcome::Delivered(denial()),
                    _ => Outcome::Completed,
                };
                self.end(pod, at, fields, outcome)
            }
            "request_failed" => self.end(pod, at, fields, Outcome::Failed(fields.error.clone())),
            "request_refused" if fields.request.is_some() => self.end(pod, at, fields, refused()),
            "request_refused" if fields.denial.as_deref() == Some("too_many_tool_calls") => {
                let call = fields.mcp_session.clone().zip(fields.call.clone());
                let decided = self.rows.iter_mut().rev().find(|row| {
                    row.pod == pod
                        && call.is_some()
                        && row.call == call
                        && matches!(row.asked, Asked::Tool(_))
                        && matches!(row.ended, None | Some((_, Outcome::Allowed)))
                });
                if let Some(decided) = decided {
                    decided.ended = Some((at, refused()));
                    return Some(decided.clone());
                }
                Some(self.push(Row::new(pod, at, fields, Asked::Unmatched).settled(at, refused())))
            }
            "request_refused" => {
                let mut row = Row::new(pod, at, fields, Asked::Model(None));
                row.opened = None;
                Some(self.push(row.settled(at, refused())))
            }
            "models_listed" => {
                Some(self.push(Row::new(pod, at, fields, Asked::Models).settled(at, refused())))
            }
            "tools_listed" => {
                Some(self.push(Row::new(pod, at, fields, Asked::Tools).settled(at, refused())))
            }
            "tool_call" => {
                let tool = Asked::Tool(fields.tool.clone().unwrap_or_default());
                let call = Row::new(pod, at, fields, tool);
                if forbidden {
                    return Some(self.push(call.settled(at, refused())));
                }
                self.push(call);
                None
            }
            _ => None,
        }
    }

    fn push(&mut self, row: Row) -> Row {
        if self.rows.len() == KEPT {
            let oldest = self.rows.iter().position(|row| row.ended.is_some());
            self.rows.remove(oldest.unwrap_or(0));
        }
        self.rows.push_back(row.clone());
        row
    }

    /// The open request `fields` names on `pod`, or a new one for a request opened before the watch
    /// began.
    fn open(&mut self, pod: &str, at: Timestamp, fields: &Fields) -> Option<&mut Row> {
        let open = |row: &Row| {
            row.pod == pod
                && row.request.is_some()
                && row.request == fields.request
                && row.ended.is_none()
        };
        if !self.rows.iter().any(open) {
            let mut row = Row::new(pod, at, fields, Asked::Model(fields.model.clone()));
            row.opened = None;
            self.push(row);
        }
        self.rows.iter_mut().rev().find(|row| open(row))
    }

    fn end(&mut self, pod: &str, at: Timestamp, fields: &Fields, outcome: Outcome) -> Option<Row> {
        let row = self.open(pod, at, fields)?;
        if row.user.is_none() {
            row.user.clone_from(&fields.user);
        }
        if row.engine.is_none() {
            row.engine.clone_from(&fields.engine);
        }
        row.ended = Some((at, outcome));
        Some(row.clone())
    }

    /// Ends each request still open on a gateway pod `gone` names, at `now`, and returns them.
    fn lose(&mut self, gone: impl Fn(&str) -> bool, now: Timestamp) -> Vec<Row> {
        let mut lost = Vec::new();
        for row in &mut self.rows {
            if row.ended.is_none() && gone(&row.pod) {
                row.ended = Some((now, Outcome::Lost));
                lost.push(row.clone());
            }
        }
        lost
    }

    /// Settles as allowed each tool call still open that its pod's log had shown by the last
    /// refresh, and returns them: the gateway writes a call's refusal for its key's load right after
    /// its decision, naming it by its MCP session and JSON-RPC id, though other requests' lines can
    /// come between.
    fn admit(&mut self) -> Vec<Row> {
        let mut admitted = Vec::new();
        for row in &mut self.rows {
            let shown = self.shown.get(&row.pod).copied();
            if row.ended.is_none()
                && matches!(row.asked, Asked::Tool(_))
                && let Some(at) = row
                    .opened
                    .filter(|at| shown.is_some_and(|shown| *at <= shown))
            {
                row.ended = Some((at, Outcome::Allowed));
                admitted.push(row.clone());
            }
        }
        self.shown = self
            .seen
            .iter()
            .filter_map(|(pod, seen)| Some((pod.clone(), seen.last()?.0)))
            .collect();
        admitted
    }

    pub fn rows(&self) -> impl DoubleEndedIterator<Item = &Row> {
        self.rows.iter()
    }
}

/// A host, as `l8s status` lists it, with its GPU use as its Lemonade reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    pub name: String,
    pub ready: bool,
    /// Its GPUs, or why they're unknown.
    pub cards: Result<Vec<Card>, String>,
    /// Its GPUs' use, in percent.
    pub busy: Option<f64>,
}

impl Host {
    /// Each of `nodes`, with its GPUs as `l8s status` reads them, and its GPU use from `busy`, by
    /// the engine Service of an engine on it.
    async fn read(
        client: Client,
        nodes: &[Node],
        lemonades: &BTreeMap<String, Result<Lemonade, String>>,
        (engines, busy): (&[Engine], &BTreeMap<String, f64>),
        problems: &mut Vec<String>,
    ) -> Vec<Self> {
        let names: Vec<String> = nodes.iter().map(ResourceExt::name_any).collect();
        let read = futures::future::join_all(
            names
                .iter()
                .map(|name| status::gpu_cards(client.clone(), name, lemonades)),
        )
        .await;
        let mut hosts = Vec::new();
        for ((node, name), cards) in nodes.iter().zip(names).zip(read) {
            let cards = cards
                .map(|(cards, _)| cards)
                .map_err(|e| e.unwrap_or_else(|| "unknown".to_owned()));
            if let Some(Err(e)) = lemonades.get(&name) {
                problems.push(format!("Lemonade on {name}: unknown, {e}"));
            }
            let busy = engines
                .iter()
                .filter(|e| e.host == name)
                .find_map(|e| busy.get(e.service.as_ref()?).copied());
            hosts.push(Host {
                ready: crate::plan::is_ready(node),
                cards,
                busy,
                name,
            });
        }
        hosts
    }
}

/// An engine, as `l8s status` lists it, with its slots and requests from the gateway's metrics,
/// and its latest answer's speed from its Lemonade's.
#[derive(Debug, Clone, PartialEq)]
pub struct Engine {
    pub host: String,
    pub model: String,
    pub tags: String,
    pub ready: bool,
    pub queue: Option<Queue>,
    pub speed: Option<Speed>,
    service: Option<String>,
}

impl Engine {
    fn of(
        engine: ModelDeployment,
        models: &BTreeMap<String, Model>,
        (queues, speeds): (&BTreeMap<String, Queue>, &BTreeMap<String, Speed>),
    ) -> Self {
        let name = engine.name_any();
        let queue = queues.get(&name).copied();
        let model = models.get(&engine.spec.model);
        Self {
            queue,
            ready: status::condition(engine.status.as_ref(), "Ready").is_ok(),
            model: model.map_or_else(|| engine.spec.model.clone(), |m| m.spec.name.clone()),
            tags: status::engine_tags(&engine, model),
            speed: speeds.get(&name).copied(),
            service: Some(engine.spec.engine_service.name),
            host: engine.spec.node,
        }
    }
}

/// What a refresh read: the hosts, the engines, the people by UID, and why any is unknown.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub hosts: Vec<Host>,
    pub engines: Vec<Engine>,
    pub people: BTreeMap<String, String>,
    pub problems: Vec<String>,
    /// The gateway's running pods, whose logs the watch follows, or why they're unknown.
    pub gateways: Result<BTreeSet<String>, String>,
}

impl Snapshot {
    /// Reads it all, as `l8s status` does, keeping each failure as a problem to show.
    async fn read(client: Client, settings: &Settings) -> Self {
        let mut problems = Vec::new();
        let nodes = Api::<Node>::all(client.clone())
            .list(&ListParams::default())
            .await
            .map_or_else(
                |e| {
                    problems.push(format!("Hosts: unknown, listing Nodes: {e}"));
                    Vec::new()
                },
                |listed| listed.items,
            );
        let users = Api::<User>::namespaced(client.clone(), &settings.namespace);
        let pods = Api::<Pod>::namespaced(client.clone(), &settings.namespace);
        let everyone = ListParams::default();
        let running = ListParams::default()
            .labels(&settings.selector("gateway"))
            .fields("status.phase=Running");
        let (lemonades, queues, relayed, engines, users, gateways) = tokio::join!(
            live::lemonades(client.clone(), settings),
            live::queues(client.clone(), settings),
            live::gateway_metrics(client.clone(), settings, "/metrics/lemonade"),
            status::declared_engines(client.clone(), settings),
            users.list(&everyone),
            pods.list(&running),
        );
        let lemonades = lemonades.unwrap_or_else(|e| {
            problems.push(format!("GPU memory: unknown, {e}"));
            BTreeMap::new()
        });
        let queues = queues.unwrap_or_else(|e| {
            problems.push(format!("Requests: unknown, {e}"));
            BTreeMap::new()
        });
        let (speeds, busy) = relayed.map_or_else(
            |e| {
                problems.push(format!("Engines' speed: unknown, {e}"));
                (BTreeMap::new(), BTreeMap::new())
            },
            |text| live::parse_lemonade_metrics(&text),
        );
        let engines: Vec<Engine> = match engines {
            Ok((engines, models)) => engines
                .into_iter()
                .map(|engine| Engine::of(engine, &models, (&queues, &speeds)))
                .collect(),
            Err(e) => {
                problems.push(format!("Engines: unknown, {e}"));
                Vec::new()
            }
        };
        let hosts = Host::read(
            client.clone(),
            &nodes,
            &lemonades,
            (&engines, &busy),
            &mut problems,
        )
        .await;
        let people = users.map_or_else(
            |e| {
                problems.push(format!("People: unknown, listing Users: {e}"));
                BTreeMap::new()
            },
            |users| {
                users
                    .items
                    .iter()
                    .filter_map(|user| Some((user.uid()?, user.name_any())))
                    .collect()
            },
        );
        let gateways = gateways
            .map(|pods| pods.items.iter().map(ResourceExt::name_any).collect())
            .map_err(|e| e.to_string());
        if let Err(e) = &gateways {
            problems.push(format!("Gateway: unknown, listing its pods: {e}"));
        }
        Self {
            hosts,
            engines,
            people,
            problems,
            gateways,
        }
    }
}

/// What the watch learns, from the cluster or from the keyboard.
enum Message {
    Line { pod: String, text: String },
    Followed { pod: String, error: Option<String> },
    Snapshot(Box<Snapshot>, Timestamp),
    Key(ratatui::crossterm::event::KeyEvent),
}

/// Follows `pod`'s gateway log from `since`, sending each line, then a `Followed` once it ends;
/// `opened` once the API server streams it, or refused to.
async fn follow(
    pods: Api<Pod>,
    pod: String,
    since: Timestamp,
    sender: mpsc::UnboundedSender<Message>,
    opened: oneshot::Sender<()>,
) {
    let params = LogParams {
        container: Some("gateway".to_owned()),
        follow: true,
        since_time: Some(since),
        ..LogParams::default()
    };
    let stream = pods.log_stream(&pod, &params).await;
    drop(opened);
    let error = match stream {
        Ok(stream) => {
            let mut lines = stream.lines();
            loop {
                match lines.try_next().await {
                    Ok(Some(text)) => {
                        let line = Message::Line {
                            pod: pod.clone(),
                            text,
                        };
                        if sender.send(line).is_err() {
                            return;
                        }
                    }
                    Ok(None) => break None,
                    Err(e) => break Some(e.to_string()),
                }
            }
        }
        Err(e) => Some(format!("reading {pod}'s log: {e}")),
    };
    drop(sender.send(Message::Followed { pod, error }));
}

/// The watch as it runs: the logs it follows, and what it shows.
struct Watcher {
    pods: Api<Pod>,
    sender: mpsc::UnboundedSender<Message>,
    following: BTreeSet<String>,
    started: Timestamp,
    plain: bool,
    zone: TimeZone,
    app: screen::App,
}

impl Watcher {
    /// Follows `pod`'s log, from where it was last read, or from when the watch began, unless it
    /// follows it already; the receiver hears once its log streams.
    fn follow(&mut self, pod: &str) -> oneshot::Receiver<()> {
        let (opened, streams) = oneshot::channel();
        if self.following.insert(pod.to_owned()) {
            let newest = self.app.trace.seen.get(pod).and_then(BTreeSet::last);
            let since = newest.map_or(self.started, |(at, _)| *at);
            let follow = follow(
                self.pods.clone(),
                pod.to_owned(),
                since,
                self.sender.clone(),
                opened,
            );
            tokio::spawn(follow);
        }
        streams
    }

    /// Acts on `message`, and returns whether to quit, or why it can't go on, as when its output
    /// fails.
    fn handle(&mut self, message: Message) -> Result<bool, String> {
        match message {
            Message::Line { pod, text } => {
                for row in self.app.trace.take(&pod, &text) {
                    if self.plain {
                        let line = row.plain(&self.app.snapshot.people, &self.zone);
                        crate::write_out(format_args!("{line}\n"))?;
                    }
                }
            }
            Message::Followed { pod, error } => {
                self.following.remove(&pod);
                if let Some(e) = error {
                    if self.plain {
                        eprintln!("l8s: {pod}'s log: {e}");
                    }
                    self.app.note(format!("{pod}'s log: {e}"));
                }
            }
            Message::Snapshot(snapshot, now) => {
                let mut ended = self.app.trace.admit();
                if let Ok(gateways) = &snapshot.gateways {
                    let live: BTreeSet<&str> = gateways
                        .iter()
                        .chain(&self.following)
                        .map(String::as_str)
                        .collect();
                    ended.extend(self.app.trace.lose(|pod| !live.contains(pod), now));
                    for pod in gateways {
                        drop(self.follow(pod));
                    }
                }
                if self.plain {
                    for row in ended {
                        let line = row.plain(&self.app.snapshot.people, &self.zone);
                        crate::write_out(format_args!("{line}\n"))?;
                    }
                }
                self.app.refresh(*snapshot);
            }
            Message::Key(key) => return Ok(self.app.press(key)),
        }
        Ok(false)
    }
}

/// How `l8s watch` shows what it sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    /// The full screen, or the compact one in a small terminal.
    Screen,
    /// The compact screen at any size.
    Compact,
    /// A line per request as it ends.
    Plain,
}

/// Runs `l8s watch`: on the screen in a terminal, as `look` asks, else a line per request as it
/// ends.
pub async fn watch(client: Client, settings: &Settings, look: Look) -> Result<(), String> {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let started = Timestamp::now();
    let first = Snapshot::read(client.clone(), settings).await;
    let gateways = match &first.gateways {
        Ok(gateways) if !gateways.is_empty() => gateways.clone(),
        Ok(_) => {
            return Err(format!(
                "no gateway pod runs in {}; l8s status says why",
                settings.namespace
            ));
        }
        Err(e) => return Err(format!("listing the gateway's pods: {e}")),
    };
    let zone = TimeZone::try_system().unwrap_or(TimeZone::UTC);
    let mut watcher = Watcher {
        pods: Api::namespaced(client.clone(), &settings.namespace),
        sender: sender.clone(),
        following: BTreeSet::new(),
        started,
        plain: look == Look::Plain || !std::io::stdout().is_terminal(),
        app: screen::App::new(first, zone.clone()),
        zone,
    };
    watcher.app.compact = look == Look::Compact;
    let streams: Vec<_> = gateways.iter().map(|pod| watcher.follow(pod)).collect();
    futures::future::join_all(streams).await;
    let refresher = {
        let sender = sender.clone();
        let settings = settings.clone();
        async move {
            loop {
                tokio::time::sleep(REFRESH).await;
                let snapshot = Snapshot::read(client.clone(), &settings).await;
                let read = Message::Snapshot(Box::new(snapshot), Timestamp::now());
                if sender.send(read).is_err() {
                    return;
                }
            }
        }
    };
    tokio::spawn(refresher);
    let mut terminal = if watcher.plain {
        eprintln!(
            "l8s: following the gateway's audit log on {}; Ctrl-C stops",
            gateways.into_iter().collect::<Vec<_>>().join(" and ")
        );
        None
    } else {
        std::thread::spawn(move || {
            while let Ok(event) = ratatui::crossterm::event::read() {
                if let ratatui::crossterm::event::Event::Key(key) = event
                    && sender.send(Message::Key(key)).is_err()
                {
                    return;
                }
            }
        });
        Some(ratatui::try_init().map_err(|e| format!("starting the screen: {e}"))?)
    };
    let mut frames = tokio::time::interval(FRAME);
    let ended = loop {
        tokio::select! {
            message = receiver.recv() => {
                match message.map_or(Ok(true), |message| watcher.handle(message)) {
                    Ok(false) => {}
                    Ok(true) => break Ok(()),
                    Err(e) => break Err(e),
                }
            }
            _ = frames.tick(), if terminal.is_some() => {
                watcher.app.frame += 1;
                if let Some(terminal) = terminal.as_mut()
                    && let Err(e) = terminal.draw(|frame| watcher.app.draw(frame, Timestamp::now()))
                {
                    break Err(format!("drawing the screen: {e}"));
                }
            }
        }
    };
    if terminal.is_some() {
        ratatui::try_restore().map_err(|e| format!("restoring the terminal: {e}"))?;
    }
    ended
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;
    use crate::config::Flags;

    /// A kind cluster's gateway's log, from `l8s watch`'s own run: alice's requests at finance, one
    /// cut by its client, three at once; bob's at legal, which no engine serves; and alice's
    /// public key, which no engine serves either.
    pub(super) const LOG: &str = include_str!("../../tests/fixtures/gateway-audit.log");

    pub(super) fn people() -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "aae58171-e659-4133-98d0-5cc7376fb90f".to_owned(),
                "alice".to_owned(),
            ),
            (
                "67326fcf-a63b-4fb9-b59d-6c9993173444".to_owned(),
                "bob".to_owned(),
            ),
        ])
    }

    #[test]
    #[ignore = "run by the_system_time_zone_is_the_one_tz_names"]
    fn the_system_time_zone_s_offset() {
        let offset =
            TimeZone::try_system().map(|zone| zone.to_offset(Timestamp::UNIX_EPOCH).seconds());
        println!("offset {offset:?}");
    }

    #[test]
    fn the_system_time_zone_is_the_one_tz_names() {
        // In a process of its own, since TZ is the process's; jiff reads TZ first on every OS.
        let ran = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "cmd::watch::tests::the_system_time_zone_s_offset",
                "--nocapture",
            ])
            .env("TZ", "America/Denver")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&ran.stdout);
        // Mountain Standard Time, 7 hours behind UTC, at the Unix epoch.
        assert!(stdout.contains("offset Ok(-25200)"), "{stdout}");
    }

    #[test]
    fn each_request_is_one_line_once_it_ends_with_who_sent_it_and_how_it_ended() {
        let mut trace = Trace::default();
        let lines: Vec<String> = LOG
            .lines()
            .flat_map(|line| trace.take("lemonade-gateway-0", line))
            .map(|row| row.plain(&people(), &TimeZone::UTC))
            .collect();
        crate::plan::golden("watch-plain", &(lines.join("\n") + "\n"));
        assert_eq!(trace.rows().count(), lines.len());
        assert!(trace.rows().all(|row| row.ended.is_some()));
    }

    #[test]
    fn a_log_followed_again_skips_the_lines_it_showed_and_a_stopped_pod_ends_its_requests_once() {
        let mut trace = Trace::default();
        let opened: Vec<&str> = LOG.lines().take(9).collect();
        for line in &opened {
            trace.take("lemonade-gateway-0", line);
        }
        let open = trace.rows().filter(|row| row.ended.is_none()).count();
        assert_eq!(open, 3);
        for line in &opened {
            assert_eq!(trace.take("lemonade-gateway-0", line), []);
        }
        assert_eq!(trace.rows().count(), 4);
        let now = Timestamp::from_second(1_797_652_000).unwrap();
        let running = BTreeSet::from(["lemonade-gateway-0".to_owned()]);
        assert_eq!(trace.lose(|pod| !running.contains(pod), now), []);
        assert_eq!(trace.rows().filter(|row| row.ended.is_none()).count(), 3);
        let lost: Vec<String> = trace
            .lose(|_| true, now)
            .iter()
            .map(|row| row.plain(&people(), &TimeZone::UTC))
            .collect();
        assert_eq!(lost.len(), 3);
        assert!(trace.rows().all(|row| row.ended.is_some()));
        assert_eq!(trace.lose(|_| true, now), []);
        assert!(
            lost[0].ends_with("  alice  finance  interactive  Qwen3-0.6B -> lemonade-finance-5304c89c@l8s-watch-control-plane  lost: its gateway pod stopped"),
            "{lost:?}"
        );
    }

    fn deployment(trusted_for: &[&str]) -> ModelDeployment {
        crate::test_support::engine(
            "lemonade-finance-1",
            "host-1",
            "qwen-model",
            trusted_for,
            &[],
        )
    }

    #[test]
    fn an_engine_s_requests_are_every_gateway_pod_s_and_its_slots_count_once() {
        let pod = |running, waiting, longest| {
            format!(
                "l8s_gateway_engine_requests{{engine=\"lemonade-finance-1\",state=\"running\"}} {running}\n\
                 l8s_gateway_engine_requests{{engine=\"lemonade-finance-1\",state=\"waiting\"}} {waiting}\n\
                 l8s_gateway_engine_slots{{engine=\"lemonade-finance-1\"}} 4\n\
                 l8s_gateway_engine_longest_wait_seconds{{engine=\"lemonade-finance-1\"}} {longest}\n"
            )
        };
        let draining = pod(3, 1, 2.5);
        let new = pod(1, 0, 0.5);
        let queues = live::parse_queues(&[draining, new].join("\n"));
        let engine = Engine::of(
            deployment(&["finance"]),
            &BTreeMap::new(),
            (&queues, &BTreeMap::new()),
        );
        let queue = Queue {
            slots: Some(4),
            running: 4,
            waiting: 1,
            longest_wait: Some(Duration::from_millis(2500)),
        };
        assert_eq!(engine.queue, Some(queue));
    }

    #[test]
    fn an_engine_s_tags_are_the_label_control_serves_it_at() {
        let tags = |trusted_for: &[&str], approved_for: &[&str]| {
            let model = crate::test_support::model("Qwen3-0.6B", approved_for);
            let models = BTreeMap::from([("qwen-model".to_owned(), model)]);
            let engine = Engine::of(
                deployment(trusted_for),
                &models,
                (&BTreeMap::new(), &BTreeMap::new()),
            );
            assert_eq!(engine.model, "Qwen3-0.6B");
            engine.tags
        };
        assert_eq!(tags(&["legal", "finance"], &["finance"]), "finance");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_listing_of_the_gateway_s_pods_loses_no_request() {
        let pod = "lemonade-gateway-0";
        let unreachable = kube::Config::new("http://127.0.0.1:1".parse().unwrap());
        let client = Client::try_from(unreachable).unwrap();
        let settings = crate::test_support::alice(Flags::default());
        let started = Timestamp::from_second(1_797_652_000).unwrap();
        let first = Snapshot {
            hosts: Vec::new(),
            engines: Vec::new(),
            people: BTreeMap::new(),
            problems: Vec::new(),
            gateways: Ok(BTreeSet::from([pod.to_owned()])),
        };
        let mut watcher = Watcher {
            pods: Api::namespaced(client.clone(), &settings.namespace),
            sender: mpsc::unbounded_channel().0,
            following: BTreeSet::from([pod.to_owned()]),
            started,
            plain: false,
            zone: TimeZone::UTC,
            app: screen::App::new(first, TimeZone::UTC),
        };
        for line in LOG.lines().take(9) {
            let line = Message::Line {
                pod: pod.to_owned(),
                text: line.to_owned(),
            };
            assert!(!watcher.handle(line).unwrap());
        }
        let read = Snapshot::read(client, &settings).await;
        assert!(
            read.problems
                .iter()
                .any(|p| p.starts_with("Gateway: unknown, listing its pods")),
            "{:?}",
            read.problems
        );
        assert!(
            !watcher
                .handle(Message::Snapshot(Box::new(read), started))
                .unwrap()
        );
        let open = watcher.app.trace.rows().filter(|row| row.ended.is_none());
        assert_eq!(open.count(), 3);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_pod_gone_from_the_listing_loses_its_requests_only_once_its_log_is_read() {
        let pod = "lemonade-gateway-0";
        let unreachable = kube::Config::new("http://127.0.0.1:1".parse().unwrap());
        let started = Timestamp::from_second(1_797_652_000).unwrap();
        let listed = |gateways: &[&str]| Snapshot {
            hosts: Vec::new(),
            engines: Vec::new(),
            people: people(),
            problems: Vec::new(),
            gateways: Ok(gateways.iter().map(|&pod| pod.to_owned()).collect()),
        };
        let mut watcher = Watcher {
            pods: Api::namespaced(Client::try_from(unreachable).unwrap(), "lemonade"),
            sender: mpsc::unbounded_channel().0,
            following: BTreeSet::from([pod.to_owned()]),
            started,
            plain: false,
            zone: TimeZone::UTC,
            app: screen::App::new(listed(&[pod]), TimeZone::UTC),
        };
        let line = |text: &str| Message::Line {
            pod: pod.to_owned(),
            text: text.to_owned(),
        };
        let lines: Vec<&str> = LOG.lines().take(12).collect();
        for text in &lines[..9] {
            assert!(!watcher.handle(line(text)).unwrap());
        }
        assert!(
            !watcher
                .handle(Message::Snapshot(Box::new(listed(&[])), started))
                .unwrap()
        );
        for text in &lines[9..11] {
            assert!(!watcher.handle(line(text)).unwrap());
        }
        let followed = Message::Followed {
            pod: pod.to_owned(),
            error: None,
        };
        assert!(!watcher.handle(followed).unwrap());
        assert!(
            !watcher
                .handle(Message::Snapshot(Box::new(listed(&[])), started))
                .unwrap()
        );
        let ended: Vec<_> = watcher
            .app
            .trace
            .rows()
            .map(|row| (row.request, row.ended.as_ref().map(|(_, how)| how.clone())))
            .collect();
        assert_eq!(
            ended,
            [
                (Some(1), Some(Outcome::Completed)),
                (Some(2), Some(Outcome::Completed)),
                (Some(3), Some(Outcome::Completed)),
                (Some(4), Some(Outcome::Lost)),
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_gateway_restarted_in_its_pod_loses_the_requests_its_last_run_left_open() {
        let pod = "lemonade-gateway-0";
        let unreachable = kube::Config::new("http://127.0.0.1:1".parse().unwrap());
        let started = Timestamp::from_second(1_797_652_000).unwrap();
        let snapshot = Snapshot {
            hosts: Vec::new(),
            engines: Vec::new(),
            people: people(),
            problems: Vec::new(),
            gateways: Ok(BTreeSet::from([pod.to_owned()])),
        };
        let mut watcher = Watcher {
            pods: Api::namespaced(Client::try_from(unreachable).unwrap(), "lemonade"),
            sender: mpsc::unbounded_channel().0,
            following: BTreeSet::from([pod.to_owned()]),
            started,
            plain: false,
            zone: TimeZone::UTC,
            app: screen::App::new(snapshot, TimeZone::UTC),
        };
        let serving = r#"{"timestamp":"2026-12-19T03:50:00.000000Z","level":"INFO","fields":{"message":"serving","listen":"0.0.0.0:13308","health":"0.0.0.0:13309","metrics":"0.0.0.0:13310"},"target":"l8s_gateway"}"#;
        let restarted = LOG
            .lines()
            .take(3)
            .map(|line| line.replace("2026-12-19T03:47:", "2026-12-19T03:51:"));
        let lines = LOG.lines().take(9).map(str::to_owned);
        for text in lines.chain([serving.to_owned()]).chain(restarted) {
            let line = Message::Line {
                pod: pod.to_owned(),
                text,
            };
            assert!(!watcher.handle(line).unwrap());
        }
        let ended: Vec<_> = watcher
            .app
            .trace
            .rows()
            .map(|row| (row.request, row.ended.as_ref().map(|(_, how)| how.clone())))
            .collect();
        assert_eq!(
            ended,
            [
                (Some(1), Some(Outcome::Completed)),
                (Some(2), Some(Outcome::Lost)),
                (Some(3), Some(Outcome::Lost)),
                (Some(4), Some(Outcome::Lost)),
                (Some(1), Some(Outcome::Completed)),
            ]
        );
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_refusal_for_its_key_s_load_marks_the_call_its_mcp_session_and_id_name() {
        let pod = "lemonade-gateway-0";
        let started = Timestamp::from_second(1_797_652_000).unwrap();
        let listed = || Snapshot {
            hosts: Vec::new(),
            engines: Vec::new(),
            people: people(),
            problems: Vec::new(),
            gateways: Ok(BTreeSet::from([pod.to_owned()])),
        };
        let audit = |tool: Option<&str>, session: &str, id: Option<&str>| {
            serde_json::json!({
                "timestamp": "2026-12-19T03:48:00.000100Z",
                "level": "INFO",
                "fields": {
                    "event.name": "l8s.decision",
                    "l8s.action": if tool.is_some() { "tool_call" } else { "request_refused" },
                    "l8s.decision": if tool.is_some() { "allow" } else { "forbid" },
                    "l8s.reason": tool.is_none().then_some("too_many_tool_calls"),
                    "user.id": "aae58171-e659-4133-98d0-5cc7376fb90f",
                    "l8s.label": "finance",
                    "gen_ai.tool.name": tool,
                    "mcp.session.id": session,
                    "jsonrpc.request.id": id,
                },
                "target": "audit",
            })
            .to_string()
        };
        let (one, other) = ("1a2b", "3c4d");
        let refused = "refused: too many tool calls";
        for (lines, shown) in [
            (
                [
                    audit(Some("runner"), one, Some("1")),
                    audit(Some("search"), one, Some("2")),
                    audit(None, one, Some("1")),
                ],
                vec![
                    format!("tool runner  {refused}"),
                    "tool search  allowed".to_owned(),
                ],
            ),
            (
                [
                    audit(Some("runner"), one, Some("3")),
                    audit(Some("search"), other, Some("3")),
                    audit(None, one, Some("3")),
                ],
                vec![
                    format!("tool runner  {refused}"),
                    "tool search  allowed".to_owned(),
                ],
            ),
            (
                [
                    audit(Some("runner"), one, None),
                    audit(Some("search"), other, Some("4")),
                    audit(None, one, None),
                ],
                vec![
                    "tool runner  allowed".to_owned(),
                    "tool search  allowed".to_owned(),
                    format!("an unmatched tool call  {refused}"),
                ],
            ),
        ] {
            let unreachable = kube::Config::new("http://127.0.0.1:1".parse().unwrap());
            let mut watcher = Watcher {
                pods: Api::namespaced(Client::try_from(unreachable).unwrap(), "lemonade"),
                sender: mpsc::unbounded_channel().0,
                following: BTreeSet::from([pod.to_owned()]),
                started,
                plain: false,
                zone: TimeZone::UTC,
                app: screen::App::new(listed(), TimeZone::UTC),
            };
            let lines = lines
                .into_iter()
                .enumerate()
                .map(|(n, text)| Message::Line {
                    pod: pod.to_owned(),
                    text: text.replace(".000100Z", &format!(".00010{n}Z")),
                });
            let snapshots = (0..2).map(|_| Message::Snapshot(Box::new(listed()), started));
            for message in lines.chain(snapshots) {
                assert_eq!(watcher.handle(message), Ok(false));
            }
            let rows: Vec<String> = watcher
                .app
                .trace
                .rows()
                .map(|row| row.plain(&people(), &TimeZone::UTC))
                .collect();
            let want: Vec<String> = shown
                .iter()
                .map(|shown| format!("03:48:00  alice  finance  {shown}"))
                .collect();
            assert_eq!(rows, want);
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn hosts_are_read_at_once_so_one_that_never_answers_holds_up_no_other() {
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", silent.local_addr().unwrap());
        let (asked, mut asks) = tokio::sync::watch::channel(0);
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((connection, _)) = silent.accept().await {
                held.push(connection);
                asked.send_replace(held.len());
            }
        });
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let nodes: Vec<Node> = ["host-1", "host-2", "host-3"]
            .into_iter()
            .map(|name| {
                serde_json::from_value(serde_json::json!({"metadata": {"name": name}})).unwrap()
            })
            .collect();
        let reading = tokio::spawn(async move {
            let (lemonades, busy) = (BTreeMap::new(), BTreeMap::new());
            Host::read(client, &nodes, &lemonades, (&[], &busy), &mut Vec::new()).await
        });
        let all = asks.wait_for(|asked| *asked == 3);
        let all = tokio::time::timeout(Duration::from_secs(10), all)
            .await
            .is_ok();
        reading.abort();
        assert!(all, "only {} of 3 hosts read at once", *asks.borrow());
    }

    #[test]
    fn a_stream_whose_key_closed_as_it_went_out_shows_as_refused_after_it_was_sent() {
        let lines: Vec<&str> = LOG.lines().take(3).collect();
        let mut closed: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
        let fields = &mut closed["fields"];
        fields["l8s.decision"] = "forbid".into();
        fields["l8s.reason"] = "session_closed".into();
        fields["l8s.answer"] = "delivered".into();
        let closed = closed.to_string();
        let mut trace = Trace::default();
        let ended: Vec<String> = [lines[0], lines[1], &closed]
            .into_iter()
            .flat_map(|line| trace.take("lemonade-gateway-0", line))
            .map(|row| row.plain(&people(), &TimeZone::UTC))
            .collect();
        assert_eq!(
            ended,
            [
                "03:47:20  alice  finance  interactive  Qwen3-0.6B -> lemonade-finance-5304c89c@l8s-watch-control-plane  answer sent, then refused: closed key"
            ]
        );
    }

    #[test]
    fn a_request_granted_again_after_its_engine_went_fails_as_it_failed() {
        let lines: Vec<&str> = LOG.lines().skip(14).take(3).collect();
        let mut refused: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        refused["timestamp"] = "2026-12-19T03:47:21.821620Z".into();
        let fields = &mut refused["fields"];
        fields["l8s.decision"] = "forbid".into();
        fields["l8s.reason"] = "unknown_deployment".into();
        fields["l8s.deployment"] = "lemonade-finance-gone".into();
        for field in ["gen_ai.request.model", "k8s.node.name"] {
            fields.as_object_mut().unwrap().remove(field);
        }
        let refused = refused.to_string();
        let mut trace = Trace::default();
        let ended: Vec<String> = [lines[0], &refused, lines[1], lines[2]]
            .into_iter()
            .flat_map(|line| trace.take("lemonade-gateway-0", line))
            .map(|row| row.plain(&people(), &TimeZone::UTC))
            .collect();
        assert_eq!(
            ended,
            [
                "03:47:23  alice  finance  interactive  Qwen3-0.6B -> lemonade-finance-5304c89c@l8s-watch-control-plane  failed in 1.4s"
            ]
        );
    }

    #[test]
    fn a_request_still_running_outlasts_the_ended_ones_the_trace_lets_go() {
        let lines: Vec<&str> = LOG.lines().take(3).collect();
        let forbidden = LOG.lines().nth(12).unwrap();
        let mut trace = Trace::default();
        for line in &lines[..2] {
            trace.take("lemonade-gateway-0", line);
        }
        for refused in 0..KEPT {
            let at = format!("03:47:{:02}.{:06}Z", 21 + refused / 100, refused % 100);
            trace.take(
                "lemonade-gateway-0",
                &forbidden.replace("03:47:21.499606Z", &at),
            );
        }
        let ended: Vec<String> = trace
            .take("lemonade-gateway-0", lines[2])
            .iter()
            .map(|row| row.plain(&people(), &TimeZone::UTC))
            .collect();
        assert_eq!(
            ended,
            [
                "03:47:20  alice  finance  interactive  Qwen3-0.6B -> lemonade-finance-5304c89c@l8s-watch-control-plane  completed in 0.1s"
            ]
        );
        assert_eq!(trace.rows().count(), KEPT);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_gateway_s_log_is_followed_from_when_the_watch_began() {
        let api = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", api.local_addr().unwrap());
        let client = Client::try_from(kube::Config::new(url.parse().unwrap())).unwrap();
        let started = Timestamp::from_second(1_797_652_000).unwrap();
        let snapshot = Snapshot {
            hosts: Vec::new(),
            engines: Vec::new(),
            people: people(),
            problems: Vec::new(),
            gateways: Ok(BTreeSet::new()),
        };
        let mut watcher = Watcher {
            pods: Api::namespaced(client, "lemonade"),
            sender: mpsc::unbounded_channel().0,
            following: BTreeSet::new(),
            started,
            plain: false,
            zone: TimeZone::UTC,
            app: screen::App::new(snapshot, TimeZone::UTC),
        };
        drop(watcher.follow("lemonade-gateway-0"));
        let (mut asked, _) = api.accept().await.unwrap();
        let mut head = vec![0; 4096];
        let read = asked.read(&mut head).await.unwrap();
        let head = String::from_utf8_lossy(&head[..read]);
        let line = head.lines().next().unwrap_or_default();
        let since = started.to_string().replace(':', "%3A");
        assert!(
            line.contains(&format!("sinceTime={since}")) && !line.contains("tailLines"),
            "{line}"
        );
    }

    #[test]
    fn a_line_stamped_with_or_before_the_last_still_counts_and_a_log_read_again_counts_once() {
        let pod = "lemonade-gateway-0";
        let mut lines: Vec<String> = LOG.lines().take(3).map(str::to_owned).collect();
        lines[2] = lines[2].replace("03:47:20.431099Z", "03:47:20.337719Z");
        assert!(lines[0].contains("03:47:20.337719Z") && lines[2].contains("request_completed"));
        let mut trace = Trace::default();
        let ended: Vec<Row> = lines
            .iter()
            .flat_map(|line| trace.take(pod, line))
            .collect();
        assert_eq!(ended.len(), 1, "{ended:?}");
        assert_eq!(
            ended[0].ended.as_ref().map(|(_, how)| how),
            Some(&Outcome::Completed)
        );
        for line in &lines {
            assert_eq!(trace.take(pod, line), []);
        }
        assert_eq!(trace.rows().count(), 1);
    }

    #[test]
    fn an_end_without_its_start_still_shows_and_a_removed_person_shows_by_uid() {
        let mut trace = Trace::default();
        let ended = LOG
            .lines()
            .find(|line| line.contains("request_completed"))
            .unwrap();
        let [row] = &trace.take("lemonade-gateway-0", ended)[..] else {
            panic!("{ended}");
        };
        assert_eq!(
            row.plain(&BTreeMap::new(), &TimeZone::UTC),
            "03:47:20  user aae58171  a request -> lemonade-finance-5304c89c  completed"
        );
        assert_eq!(trace.take("lemonade-gateway-0", "not JSON"), []);
        assert_eq!(
            trace.take(
                "lemonade-gateway-0",
                r#"{"timestamp":"2026-12-19T03:43:59.925235Z","level":"INFO","fields":{"message":"serving","listen":"0.0.0.0:13308","health":"0.0.0.0:13309","metrics":"0.0.0.0:13310"},"target":"l8s_gateway"}"#
            ),
            []
        );
    }
}
