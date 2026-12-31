//! The gateway's metrics on a port of their own, which never name a person, key, session,
//! prompt, or answer, nor in a label a request, and Lemonade's own beside them, relayed.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use control::TraceId;
use http::{Method, Request, Response, StatusCode};
use parking_lot::Mutex;
use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::exemplar::HistogramWithExemplars;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::Histogram;
use prometheus_client::registry::{Registry, Unit};
use tokio::time::Instant;

use crate::fields::Route;
use crate::routes::full;
use crate::{Body, Gateway};

pub const MODELS: &str = "models";

pub const TOOLS: &str = "mcp";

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
    code: String,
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

/// An exemplar's link from a histogram's bucket to the last request it counted.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct Trace {
    trace_id: String,
}

type Linked = HistogramWithExemplars<Trace>;

/// An engine at a scrape: the tags of the keys it serves, once control reports it, its slots, but
/// none once control no longer serves it and it holds no request, its requests running and waiting,
/// and its oldest waiting request's wait for a slot.
pub struct EngineLoad<'a> {
    pub name: &'a str,
    pub tags: Option<&'a str>,
    pub slots: Option<usize>,
    pub running: usize,
    pub waiting: usize,
    pub leases: usize,
    pub longest_wait: Duration,
}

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
    pub bodies_held: u64,
    pub body_budget: u64,
}

pub struct Metrics {
    registry: Registry,
    requests: Family<Answered, Counter>,
    first_token: Family<Client, Linked, fn() -> Linked>,
    engine_requests: Family<Engine, Gauge>,
    engine_slots: Family<EngineName, Gauge>,
    engine_leases: Family<EngineName, Gauge>,
    /// Held while a scrape updates and encodes, as each clears the leases' family first.
    scraping: Mutex<()>,
    reprefills: Family<EngineName, Counter>,
    /// The engines `engine_slots` reports.
    slotted: Mutex<BTreeSet<String>>,
    engine_wait: Family<EngineName, Histogram, fn() -> Histogram>,
    longest_wait: Family<EngineName, Gauge<f64, AtomicU64>>,
    duration: Family<RouteName, Linked, fn() -> Linked>,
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
        let first_token: Family<Client, Linked, fn() -> Linked> =
            Family::new_with_constructor(|| Linked::new(FIRST_TOKEN_BUCKETS.into_iter()));
        // At zero from the start, so a rate counts the first requests too.
        for kind in ["agent", "chat"] {
            drop(first_token.get_or_create(&Client { kind }));
        }
        let metrics = Self {
            registry: Registry::default(),
            requests: Family::default(),
            first_token,
            engine_requests: Family::default(),
            engine_slots: Family::default(),
            engine_leases: Family::default(),
            scraping: Mutex::default(),
            reprefills: Family::default(),
            slotted: Mutex::default(),
            engine_wait: Family::new_with_constructor(|| Histogram::new(ENGINE_WAIT_BUCKETS)),
            longest_wait: Family::default(),
            duration: Family::new_with_constructor(|| Linked::new(DURATION_BUCKETS.into_iter())),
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
            "Requests by route, the tags of their key, how they ended (ok, cut, engine_error, or the refusal's code), and the HTTP status sent, or its class (5xx) if unregistered",
            self.requests.clone(),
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
        registry.register(
            "engine_leases",
            "Agent and background Sessions each engine serves at once, at most its slots: those with a request running there, or whose last one there ended within the session lease",
            self.engine_leases.clone(),
        );
        registry.register(
            "engine_reprefills",
            "Requests whose engine's cache served under half of the prompt their Session last sent, read again from the start; only engines whose answers say what their cache served have one",
            self.reprefills.clone(),
        );
        registry.register_with_unit(
            "engine_wait",
            "Time each request admitted to an engine waited for one of its slots, until it got one, gave up at the slot wait, or its client left",
            Unit::Seconds,
            self.engine_wait.clone(),
        );
        registry.register_with_unit(
            "engine_longest_wait",
            "Each engine's longest wait for a slot: the oldest request's still waiting",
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
    /// An engine's or agentgateway's status passes through, so one no registry lists counts by
    /// its class alone.
    pub fn request(&self, route: &'static str, tags: &str, outcome: &'static str, sent: StatusCode) {
        let code = match sent.canonical_reason() {
            Some(_) => sent.as_str().to_owned(),
            None => format!("{}xx", sent.as_u16() / 100),
        };
        self.requests
            .get_or_create(&Answered {
                route,
                tags: tags.to_owned(),
                outcome,
                code,
            })
            .inc();
    }

    /// Counts a request that `engine`'s cache served, and whether it read its Session's prompt again.
    pub fn prompt_cached(&self, engine: &str, read_again: bool) {
        let counter = self.reprefills.get_or_create(&EngineName {
            engine: engine.to_owned(),
        });
        if read_again {
            counter.inc();
        }
    }

    pub fn engine_wait(&self, engine: &str, waited: Duration) {
        self.engine_wait
            .get_or_create(&EngineName {
                engine: engine.to_owned(),
            })
            .observe(waited.as_secs_f64());
    }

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

    pub fn duration(&self, route: &'static str, took: Duration, trace_id: TraceId) {
        let trace = Trace {
            trace_id: trace_id.to_string(),
        };
        self.duration
            .get_or_create(&RouteName { route })
            .observe(took.as_secs_f64(), Some(trace), None);
    }

    pub fn first_token(&self, agent: bool, after: Duration, trace_id: TraceId) {
        let kind = if agent { "agent" } else { "chat" };
        let trace = Trace {
            trace_id: trace_id.to_string(),
        };
        self.first_token
            .get_or_create(&Client { kind })
            .observe(after.as_secs_f64(), Some(trace), None);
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
                self.engine_slots.remove(&EngineName { engine: gone.clone() });
            }
            *slotted = reported;
        } else {
            slotted.extend(reported);
        }
    }

    /// An engine's series start at zero, so a rate counts its first requests too.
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
        let _scraping = self.scraping.lock();
        for route in Route::ALL {
            drop(self.duration.get_or_create(&RouteName { route: route.as_str() }));
        }
        self.control_current.set(i64::from(control_current));
        self.bodies_held.set(i64::try_from(bodies_held).unwrap_or(i64::MAX));
        self.body_budget.set(i64::try_from(body_budget).unwrap_or(i64::MAX));
        for (family, value) in [
            (&self.users, users.map(|n| i64::try_from(n).unwrap_or(i64::MAX))),
            (&self.sessions, sessions.map(|n| i64::try_from(n).unwrap_or(i64::MAX))),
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
        // Leases end with their engine, so the family holds only this scrape's engines.
        self.engine_leases.clear();
        for engine in engines {
            for (state, count) in [("running", engine.running), ("waiting", engine.waiting)] {
                self.engine_requests
                    .get_or_create(&Engine {
                        engine: engine.name.to_owned(),
                        state,
                    })
                    .set(i64::try_from(count).unwrap_or(i64::MAX));
            }
            self.engine_leases
                .get_or_create(&EngineName {
                    engine: engine.name.to_owned(),
                })
                .set(i64::try_from(engine.leases).unwrap_or(i64::MAX));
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
            let routes = Route::ALL.map(Route::as_str).into_iter().chain([MODELS, TOOLS]);
            for route in routes {
                drop(self.requests.get_or_create(&Answered {
                    route,
                    tags: tags.to_owned(),
                    outcome: "ok",
                    code: StatusCode::OK.as_str().to_owned(),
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

impl Gateway {
    pub async fn metrics<B>(&self, request: &Request<B>, certificate_expires: Option<u64>) -> Response<Body> {
        match (request.method(), request.uri().path()) {
            (&Method::GET, "/metrics") => {}
            (&Method::GET, "/metrics/lemonade") => return self.lemonade_metrics().await,
            _ => return full(StatusCode::NOT_FOUND, "text/plain", "not found"),
        }
        let labels = self.control.engine_labels();
        let engines_known = labels.is_some();
        let reported: BTreeMap<String, String> = labels
            .unwrap_or_default()
            .iter()
            .map(|(engine, label)| (engine.clone(), label.to_string()))
            .collect();
        let mut loads: BTreeMap<String, (usize, usize)> =
            reported.keys().map(|engine| (engine.clone(), (0, 0))).collect();
        loads.extend(self.queue.loads());
        let leases = self.queue.leases();
        // An engine control deleted keeps idle leases until they expire, but isn't reported.
        for engine in leases
            .keys()
            .filter(|engine| !engines_known || reported.contains_key(*engine))
        {
            loads.entry(engine.clone()).or_default();
        }
        let now = Instant::now();
        let waits = self.waits.lock();
        let engines: Vec<EngineLoad> = loads
            .iter()
            .map(|(engine, (running, waiting))| EngineLoad {
                name: engine,
                tags: reported.get(engine).map(String::as_str),
                slots: (!engines_known || reported.contains_key(engine) || running + waiting > 0)
                    .then_some(self.config.engine_parallel),
                running: *running,
                waiting: *waiting,
                leases: leases.get(engine).copied().unwrap_or_default(),
                longest_wait: waits.get(engine).map_or(Duration::ZERO, |w| w.longest(now)),
            })
            .collect();
        drop(waits);
        let text = self.metrics.encode(&Scrape {
            engines: &engines,
            engines_known,
            users: self.control.users(),
            sessions: self.control.sessions(),
            control_current: self.control.current().is_ok(),
            certificate_expires,
            bodies_held: u64::from(self.config.body_budget)
                .saturating_sub(u64::try_from(self.body_budget.available_permits()).unwrap_or(u64::MAX)),
            body_budget: u64::from(self.config.body_budget),
        });
        full(
            StatusCode::OK,
            "application/openmetrics-text; version=1.0.0; charset=utf-8",
            text,
        )
    }
}

#[cfg(test)]
mod tests;
