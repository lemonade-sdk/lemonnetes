//! Lemonade's own metrics, read with its key from each engine Service, and relayed with only the
//! labels that name a model or an engine's kind.

use std::collections::{BTreeMap, BTreeSet};

use http::{Response, StatusCode};

use crate::routes::full;
use crate::{Body, Gateway};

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

impl Gateway {
    /// Lemonade's own metrics, from each engine Service control knows, read with Lemonade's key
    /// so Prometheus needs none, relayed as `metrics::relay` keeps them. A Service that doesn't
    /// answer is left out; if none does, the scrape fails.
    pub(crate) async fn lemonade_metrics(&self) -> Response<Body> {
        let services = self.control.engine_services().unwrap_or_default();
        let scraped =
            futures::future::join_all(services.iter().map(|(service, endpoint)| async move {
                let Some(endpoint) = endpoint else {
                    tracing::warn!(service, "no ready endpoint to read Lemonade's metrics from");
                    return None;
                };
                let Some(body) = self.ask(endpoint, "/metrics").await else {
                    tracing::warn!(service, "couldn't read Lemonade's metrics");
                    return None;
                };
                String::from_utf8(body.into())
                    .ok()
                    .map(|text| (service.as_str(), text))
            }))
            .await;
        let answered: Vec<(&str, bool)> = services
            .keys()
            .zip(&scraped)
            .map(|(service, read)| (service.as_str(), read.is_some()))
            .collect();
        self.metrics.lemonade_scraped(&answered);
        let scraped: Vec<(&str, &str)> = scraped
            .iter()
            .flatten()
            .map(|(service, text)| (*service, text.as_str()))
            .collect();
        if scraped.is_empty() && !services.is_empty() {
            return full(
                StatusCode::BAD_GATEWAY,
                "text/plain",
                "no engine Service's Lemonade answered",
            );
        }
        full(
            StatusCode::OK,
            "text/plain; version=0.0.4; charset=utf-8",
            relay(&scraped),
        )
    }
}

#[cfg(test)]
mod tests;
