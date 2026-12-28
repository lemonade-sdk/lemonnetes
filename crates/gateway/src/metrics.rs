//! The gateway's metrics, in Prometheus's text format on a port of their own: totals by route,
//! tags, outcome, and engine, and never a person, key, session, request, prompt, or answer. Beside
//! them, Lemonade's own, relayed with only the labels that name a model or an engine's kind.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicU64;
use std::time::Duration;

#[cfg(not(all(test, feature = "shuttle")))]
use parking_lot::Mutex;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::{Registry, Unit};
#[cfg(all(test, feature = "shuttle"))]
use shuttle_parking_lot::Mutex;

use crate::fields::{Route, Usage};

/// The route of `/v1/models`, which carries no prompt.
pub const MODELS: &str = "models";

/// The route of `/mcp`, the tools'.
pub const TOOLS: &str = "mcp";

/// The labels of Lemonade's metrics the relay keeps. It drops every other, such as `checkpoint`,
/// whose repository path can name a person, and any a later Lemonade adds.
const LEMONADE_LABELS: [&str; 7] = [
    "model_name",
    "device",
    "recipe",
    "type",
    "version",
    "le",
    "quantile",
];

/// With 2 s a bound, as the roadmap's chat target is.
const FIRST_TOKEN_BUCKETS: [f64; 16] = [
    0.05, 0.1, 0.2, 0.3, 0.5, 0.75, 1.0, 1.5, 2.0, 2.5, 5.0, 10.0, 20.0, 30.0, 60.0, 120.0,
];

/// From a few milliseconds' wait for a slot to twice the 300 s after which the chart's default
/// refuses a request as busy.
const ENGINE_WAIT_BUCKETS: [f64; 15] = [
    0.005, 0.01, 0.05, 0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0, 120.0, 300.0, 600.0,
];

/// Up to the 10 minutes an answer that isn't streamed may take.
const DURATION_BUCKETS: [f64; 14] = [
    0.1, 0.25, 0.5, 1.0, 2.0, 5.0, 10.0, 20.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1200.0,
];

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct Answered {
    route: &'static str,
    tags: String,
    outcome: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct Tokens {
    engine: String,
    kind: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct Client {
    kind: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct Engine {
    engine: String,
    state: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct EngineName {
    engine: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct EngineService {
    engine_service: String,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct RouteName {
    route: &'static str,
}

/// An engine at a scrape: the tags of the keys it serves, once control reports it, its slots, but
/// none once control no longer serves it and it holds no request, its requests running and waiting,
/// and its longest wait for a slot, now or lately.
pub struct EngineLoad<'a> {
    pub name: &'a str,
    pub tags: Option<&'a str>,
    pub slots: Option<usize>,
    pub running: usize,
    pub waiting: usize,
    pub longest_wait: Duration,
}

/// What a scrape reads from the gateway's state.
pub struct Scrape<'a> {
    pub engines: &'a [EngineLoad<'a>],
    /// Whether `engines` holds every engine control serves, so one no longer among those with slots
    /// is gone; not while control can't decide.
    pub engines_known: bool,
    /// Control's counts, `None` while it can't decide.
    pub users: Option<usize>,
    pub sessions: Option<usize>,
    pub control_current: bool,
    pub certificate_expires: Option<u64>,
    /// Bytes of request bodies held against the budget, and the budget.
    pub bodies_held: u64,
    pub body_budget: u64,
}

pub struct Metrics {
    registry: Registry,
    requests: Family<Answered, Counter>,
    tokens: Family<Tokens, Counter>,
    first_token: Family<Client, Histogram, fn() -> Histogram>,
    engine_requests: Family<Engine, Gauge>,
    engine_slots: Family<EngineName, Gauge>,
    /// The engines `engine_slots` reports.
    slotted: Mutex<BTreeSet<String>>,
    engine_wait: Family<EngineName, Histogram, fn() -> Histogram>,
    longest_wait: Family<EngineName, Gauge<f64, AtomicU64>>,
    duration: Family<RouteName, Histogram, fn() -> Histogram>,
    control_current: Gauge,
    bodies_held: Gauge,
    body_budget: Gauge,
    /// Control's counts, with no labels, and none while control can't decide.
    users: Family<[(&'static str, &'static str); 0], Gauge>,
    sessions: Family<[(&'static str, &'static str); 0], Gauge>,
    certificate_expires: Family<[(&'static str, &'static str); 0], Gauge>,
    lemonade_scraped: Family<EngineService, Gauge>,
}

impl Default for Metrics {
    fn default() -> Self {
        let first_token: Family<Client, Histogram, fn() -> Histogram> =
            Family::new_with_constructor(|| Histogram::new(FIRST_TOKEN_BUCKETS));
        // At zero from the start, so a rate counts the first requests too.
        for kind in ["agent", "chat"] {
            drop(first_token.get_or_create(&Client { kind }));
        }
        let metrics = Self {
            registry: Registry::default(),
            requests: Family::default(),
            tokens: Family::default(),
            first_token,
            engine_requests: Family::default(),
            engine_slots: Family::default(),
            slotted: Mutex::default(),
            engine_wait: Family::new_with_constructor(|| Histogram::new(ENGINE_WAIT_BUCKETS)),
            longest_wait: Family::default(),
            duration: Family::new_with_constructor(|| Histogram::new(DURATION_BUCKETS)),
            control_current: Gauge::default(),
            bodies_held: Gauge::default(),
            body_budget: Gauge::default(),
            users: Family::default(),
            sessions: Family::default(),
            certificate_expires: Family::default(),
            lemonade_scraped: Family::default(),
        };
        metrics.registered()
    }
}

impl Metrics {
    /// The metrics with each family in the registry.
    fn registered(mut self) -> Self {
        let root = &mut self.registry;
        root.register("l8s_users", "Users control knows", self.users.clone());
        root.register(
            "l8s_sessions",
            "Sessions control knows, open or not yet ended",
            self.sessions.clone(),
        );
        let registry = root.sub_registry_with_prefix("l8s_gateway");
        registry.register(
            "requests",
            "Requests by route, the tags of their key, and how they ended: ok, cut, engine_error, or the refusal's code",
            self.requests.clone(),
        );
        registry.register(
            "tokens",
            "Prompt and completion tokens each engine reported in its answers",
            self.tokens.clone(),
        );
        registry.register_with_unit(
            "first_token",
            "Time from a request's arrival to the first generated output of its streamed answer, for agents (requests with tools) and chat",
            Unit::Seconds,
            self.first_token.clone(),
        );
        registry.register(
            "engine_requests",
            "Requests each engine is running, and those waiting for it",
            self.engine_requests.clone(),
        );
        registry.register(
            "engine_slots",
            "Slots each engine has: the requests the gateway runs on it at once",
            self.engine_slots.clone(),
        );
        registry.register_with_unit(
            "engine_wait",
            "Time each request admitted to an engine waited for one of its slots, until it got one, gave up at the slot wait, or its client left",
            Unit::Seconds,
            self.engine_wait.clone(),
        );
        registry.register_with_unit(
            "engine_longest_wait",
            "Each engine's longest wait for a slot: the oldest request's still waiting, or one that ended in the last 5 minutes",
            Unit::Seconds,
            self.longest_wait.clone(),
        );
        registry.register_with_unit(
            "request_duration",
            "Time from a request's arrival to the end of the answer its engine gave, by route",
            Unit::Seconds,
            self.duration.clone(),
        );
        registry.register(
            "control_current",
            "1 while control's watches are current enough to decide from, and 0 while it refuses every request",
            self.control_current.clone(),
        );
        registry.register_with_unit(
            "bodies_held",
            "Bytes of request bodies held against the budget, twice each body's length while it's read, then the size sent on, until it's sent",
            Unit::Bytes,
            self.bodies_held.clone(),
        );
        registry.register_with_unit(
            "body_budget",
            "The bytes of request bodies the gateway holds at once, past which a request waits and then is refused as gateway_busy",
            Unit::Bytes,
            self.body_budget.clone(),
        );
        registry.register(
            "lemonade_scrape_ok",
            "1 if the gateway read each engine Service's Lemonade metrics at the last relay, 0 if not",
            self.lemonade_scraped.clone(),
        );
        registry.register_with_unit(
            "certificate_expiration_timestamp",
            "When the certificate the gateway serves expires, in seconds since the Unix epoch",
            Unit::Seconds,
            self.certificate_expires.clone(),
        );
        self
    }
}

impl Metrics {
    pub fn request(&self, route: &'static str, tags: &str, outcome: &'static str) {
        self.requests
            .get_or_create(&Answered {
                route,
                tags: tags.to_owned(),
                outcome,
            })
            .inc();
    }

    pub fn tokens(&self, engine: &str, usage: Usage) {
        for (kind, count) in [("prompt", usage.prompt), ("completion", usage.completion)] {
            if let Some(count) = count {
                self.tokens
                    .get_or_create(&Tokens {
                        engine: engine.to_owned(),
                        kind,
                    })
                    .inc_by(count);
            }
        }
    }

    pub fn engine_wait(&self, engine: &str, waited: Duration) {
        self.engine_wait
            .get_or_create(&EngineName {
                engine: engine.to_owned(),
            })
            .observe(waited.as_secs_f64());
    }

    /// Whether each engine Service's Lemonade answered the last relay, and no others.
    pub fn lemonade_scraped(&self, services: &[(&str, bool)]) {
        self.lemonade_scraped.clear();
        for (service, answered) in services {
            self.lemonade_scraped
                .get_or_create(&EngineService {
                    engine_service: (*service).to_owned(),
                })
                .set(i64::from(*answered));
        }
    }

    pub fn duration(&self, route: &'static str, took: Duration) {
        self.duration
            .get_or_create(&RouteName { route })
            .observe(took.as_secs_f64());
    }

    pub fn first_token(&self, agent: bool, after: Duration) {
        let kind = if agent { "agent" } else { "chat" };
        self.first_token
            .get_or_create(&Client { kind })
            .observe(after.as_secs_f64());
    }

    /// Sets the slots of each of `engines` that has them, and once `engines_known`, stops reporting
    /// those of an engine gone.
    fn report_slots(&self, engines: &[EngineLoad], engines_known: bool) {
        let mut slotted = self.slotted.lock();
        let mut reported = BTreeSet::new();
        for engine in engines {
            if let Some(slots) = engine.slots {
                self.engine_slots
                    .get_or_create(&EngineName {
                        engine: engine.name.to_owned(),
                    })
                    .set(i64::try_from(slots).unwrap_or(i64::MAX));
                reported.insert(engine.name.to_owned());
            }
        }
        if engines_known {
            for gone in slotted.difference(&reported) {
                self.engine_slots.remove(&EngineName {
                    engine: gone.clone(),
                });
            }
            *slotted = reported;
        } else {
            slotted.extend(reported);
        }
    }

    /// The metrics as Prometheus reads them, with what `scrape` read. An engine's series start at
    /// zero, so a rate counts its first requests too.
    pub fn encode(&self, scrape: &Scrape) -> String {
        let Scrape {
            engines,
            engines_known,
            users,
            sessions,
            control_current,
            certificate_expires,
            bodies_held,
            body_budget,
        } = *scrape;
        for route in Route::ALL {
            drop(self.duration.get_or_create(&RouteName {
                route: route.as_str(),
            }));
        }
        self.control_current.set(i64::from(control_current));
        self.bodies_held
            .set(i64::try_from(bodies_held).unwrap_or(i64::MAX));
        self.body_budget
            .set(i64::try_from(body_budget).unwrap_or(i64::MAX));
        for (family, value) in [
            (
                &self.users,
                users.map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
            ),
            (
                &self.sessions,
                sessions.map(|n| i64::try_from(n).unwrap_or(i64::MAX)),
            ),
            (
                &self.certificate_expires,
                certificate_expires.map(|at| i64::try_from(at).unwrap_or(i64::MAX)),
            ),
        ] {
            if let Some(value) = value {
                family.get_or_create(&[]).set(value);
            } else {
                family.clear();
            }
        }
        self.report_slots(engines, engines_known);
        for engine in engines {
            for (state, count) in [("running", engine.running), ("waiting", engine.waiting)] {
                self.engine_requests
                    .get_or_create(&Engine {
                        engine: engine.name.to_owned(),
                        state,
                    })
                    .set(i64::try_from(count).unwrap_or(i64::MAX));
            }
            for kind in ["prompt", "completion"] {
                drop(self.tokens.get_or_create(&Tokens {
                    engine: engine.name.to_owned(),
                    kind,
                }));
            }
            drop(self.engine_wait.get_or_create(&EngineName {
                engine: engine.name.to_owned(),
            }));
            self.longest_wait
                .get_or_create(&EngineName {
                    engine: engine.name.to_owned(),
                })
                .set(engine.longest_wait.as_secs_f64());
            let Some(tags) = engine.tags else {
                continue;
            };
            let routes = Route::ALL
                .map(Route::as_str)
                .into_iter()
                .chain([MODELS, TOOLS]);
            for route in routes {
                drop(self.requests.get_or_create(&Answered {
                    route,
                    tags: tags.to_owned(),
                    outcome: "ok",
                }));
            }
        }
        let mut text = String::new();
        if let Err(error) = encode(&mut text, &self.registry) {
            tracing::warn!(%error, "couldn't encode the metrics");
        }
        text
    }
}

/// One family of relayed metrics: its first `# HELP` and `# TYPE` lines, and its samples.
#[derive(Default)]
struct Relayed<'a> {
    help: Option<&'a str>,
    kind: Option<&'a str>,
    samples: Vec<String>,
}

/// Lemonade's metrics, as each engine Service in `scraped` served them in Prometheus's text
/// format, merged by family, each sample with its `engine_service` and only the labels in
/// `LEMONADE_LABELS`. A sample that doesn't parse is left out, and so is one whose series, with
/// only those labels, an earlier sample already gave.
pub fn relay(scraped: &[(&str, &str)]) -> String {
    let mut families: BTreeMap<&str, Relayed> = BTreeMap::new();
    let mut series = BTreeSet::new();
    for (service, text) in scraped {
        for line in text.lines() {
            if let Some(comment) = line.strip_prefix("# ") {
                let mut words = comment.splitn(3, ' ');
                let (Some(kind), Some(name)) = (words.next(), words.next()) else {
                    continue;
                };
                let family = families.entry(name).or_default();
                match kind {
                    "HELP" => family.help = family.help.or(Some(line)),
                    "TYPE" => family.kind = family.kind.or(Some(line)),
                    _ => {}
                }
                continue;
            }
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((name, labeled, value)) = relabeled(line, service) else {
                continue;
            };
            if !series.insert(labeled.clone()) {
                continue;
            }
            let sample = format!("{labeled}{value}");
            let typed = |family: &str| families.get(family).is_some_and(|f| f.kind.is_some());
            let family = if typed(name) {
                name
            } else {
                ["_bucket", "_sum", "_count"]
                    .iter()
                    .filter_map(|suffix| name.strip_suffix(suffix))
                    .find(|base| typed(base))
                    .unwrap_or(name)
            };
            families.entry(family).or_default().samples.push(sample);
        }
    }
    let mut text = String::new();
    for family in families.values() {
        for line in family.help.iter().chain(&family.kind) {
            text.push_str(line);
            text.push('\n');
        }
        for sample in &family.samples {
            text.push_str(sample);
            text.push('\n');
        }
    }
    text
}

/// A sample's metric name, its series with `engine_service` and only the first of each label in
/// `LEMONADE_LABELS`, and its value, or `None` if it doesn't parse.
fn relabeled<'a>(line: &'a str, service: &str) -> Option<(&'a str, String, &'a str)> {
    let (name, mut rest) = line.split_at(line.find(['{', ' '])?);
    let mut labels = vec![format!("engine_service=\"{service}\"")];
    let mut named = BTreeSet::new();
    if let Some(pairs) = rest.strip_prefix('{') {
        rest = pairs;
        loop {
            rest = rest.trim_start_matches([',', ' ']);
            if let Some(value) = rest.strip_prefix('}') {
                rest = value;
                break;
            }
            let (label, quoted) = rest.split_once("=\"")?;
            let mut escaped = false;
            let (close, _) = quoted.char_indices().find(|&(_, c)| {
                let closes = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                closes
            })?;
            if LEMONADE_LABELS.contains(&label.trim()) && named.insert(label.trim()) {
                labels.push(format!("{}=\"{}\"", label.trim(), quoted.get(..close)?));
            }
            rest = quoted.get(close + 1..)?;
        }
    }
    Some((name, format!("{name}{{{}}}", labels.join(",")), rest))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lemonades_metrics_are_relayed_by_family_with_their_service_and_only_kept_labels() {
        let lemonade = include_str!("../tests/lemonade-metrics.txt");
        let other = concat!(
            "# HELP lemonade_server_up Whether the Lemonade server is running.\n",
            "# TYPE lemonade_server_up gauge\n",
            "lemonade_server_up 1\n",
            "# HELP lemonade_wait_seconds A histogram a later Lemonade might add.\n",
            "# TYPE lemonade_wait_seconds histogram\n",
            "lemonade_wait_seconds_bucket{model_name=\"a \\\"b\\\" {c}\",le=\"0.5\",user=\"alice\"} 2\n",
            "lemonade_wait_seconds_bucket{model_name=\"a \\\"b\\\" {c}\",le=\"+Inf\",user=\"alice\"} 3\n",
            "lemonade_wait_seconds_sum{model_name=\"a \\\"b\\\" {c}\",user=\"alice\"} 1.5\n",
            "lemonade_wait_seconds_count{model_name=\"a \\\"b\\\" {c}\",user=\"alice\"} 3\n",
            "lemonade_broken{model_name=\"unclosed} 1\n",
        );
        let relayed = relay(&[("lemonade-a", lemonade), ("lemonade-b", other)]);
        // Checked first, and never printed, so a failure below can print the text.
        for (what, value) in [
            ("a model's source", "checkpoint"),
            ("a model's repository", "unsloth"),
            ("an unknown label", "user="),
            ("a person's name", "alice"),
            ("a line that doesn't parse", "lemonade_broken"),
        ] {
            let found = relayed.lines().position(|line| line.contains(value));
            assert!(
                found.is_none(),
                "the relay keeps {what} on line {}",
                found.map_or(0, |n| n + 1)
            );
        }
        let samples = |text: &str| text.lines().filter(|l| !l.starts_with('#')).count();
        assert_eq!(
            samples(&relayed),
            samples(lemonade) + samples(other) - 1,
            "{relayed}"
        );
        for expected in [
            r#"lemonade_server_up{engine_service="lemonade-a"} 1"#,
            r#"lemonade_server_up{engine_service="lemonade-b"} 1"#,
            r#"lemonade_loaded_models{engine_service="lemonade-a"} 1"#,
            r#"lemonade_model_requests_total{engine_service="lemonade-a",device="gpu",model_name="lemonade-qwen-public-35d0ff72",recipe="llamacpp",type="llm"} 38"#,
            r#"lemonade_max_loaded_models{engine_service="lemonade-a",type="llm"} 1"#,
            r#"lemonade_wait_seconds_bucket{engine_service="lemonade-b",model_name="a \"b\" {c}",le="+Inf"} 3"#,
            r#"lemonade_wait_seconds_count{engine_service="lemonade-b",model_name="a \"b\" {c}"} 3"#,
        ] {
            assert!(
                relayed.lines().any(|l| l == expected),
                "{expected}\n{relayed}"
            );
        }
        let mut family = "";
        let mut seen = BTreeSet::new();
        for line in relayed.lines() {
            if let Some(typed) = line.strip_prefix("# TYPE ") {
                family = typed.split(' ').next().unwrap();
                assert!(seen.insert(family), "{family} is typed twice\n{relayed}");
            } else if !line.starts_with('#') {
                assert!(
                    seen.insert(line) && line.starts_with(family),
                    "{line} is outside its family\n{relayed}"
                );
            }
        }
        assert_eq!(relayed.matches("# HELP lemonade_server_up ").count(), 1);
    }

    #[test]
    fn a_repeated_label_or_a_series_the_dropped_labels_told_apart_is_relayed_once() {
        let text = concat!(
            "# TYPE lemonade_model_loaded gauge\n",
            "lemonade_model_loaded{model_name=\"a\",model_name=\"b\",checkpoint=\"x/one\"} 1\n",
            "lemonade_model_loaded{model_name=\"a\",checkpoint=\"x/two\"} 0\n",
            "lemonade_model_loaded{model_name=\"c\"} 1\n",
        );
        let relayed = relay(&[("lemonade-a", text)]);
        let samples: Vec<&str> = relayed.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(
            samples,
            [
                r#"lemonade_model_loaded{engine_service="lemonade-a",model_name="a"} 1"#,
                r#"lemonade_model_loaded{engine_service="lemonade-a",model_name="c"} 1"#,
            ],
            "{relayed}"
        );
    }
}
