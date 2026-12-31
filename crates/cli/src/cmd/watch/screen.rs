//! `l8s watch`'s screen: the engines and their slots, the requests as they go, and each host's GPU
//! memory, or its requests, over time.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use k8s_openapi::jiff::Timestamp;
use k8s_openapi::jiff::tz::TimeZone;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use super::{Asked, Outcome, Row, SAMPLES, Snapshot, Trace};
use crate::cluster::live::{self, Card};

const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Which requests and engines show: all, or one person's, one label's, or one host's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Filter {
    person: Option<String>,
    label: Option<String>,
    host: Option<String>,
}

/// What a host's sparkline samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Measure {
    Busy,
    Memory,
    Ended,
}

/// What the screen shows, and what it's kept to show next.
#[derive(Debug, Clone)]
pub struct App {
    pub snapshot: Snapshot,
    pub trace: Trace,
    /// Counts the frames drawn, which move the requests in flight along.
    pub frame: u64,
    /// Whether to draw the compact screen at any size.
    pub compact: bool,
    zone: TimeZone,
    /// Each host's samples, oldest first, and what they are: its GPU use in percent, or its GPU
    /// memory in use, in bytes, or with no GPU, the requests there whose ends were read since the
    /// refresh before.
    history: BTreeMap<String, (Measure, VecDeque<u64>)>,
    filter: Filter,
    /// The screen as it was when paused, drawn until unpaused.
    paused: Option<Box<(App, Timestamp)>>,
    notes: VecDeque<String>,
}

impl App {
    pub fn new(snapshot: Snapshot, zone: TimeZone) -> Self {
        let mut app = Self {
            snapshot: snapshot.clone(),
            trace: Trace::default(),
            frame: 0,
            compact: false,
            zone,
            history: BTreeMap::new(),
            filter: Filter::default(),
            paused: None,
            notes: VecDeque::new(),
        };
        app.refresh(snapshot);
        app
    }

    /// Takes a new `snapshot`, and samples each host's sparkline.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Lemonade's GPU use is a percent, from 0 to 100"
    )]
    pub fn refresh(&mut self, snapshot: Snapshot) {
        for host in &snapshot.hosts {
            let (measure, sample) = match (&host.cards, host.busy) {
                (Ok(cards), Some(busy)) if !cards.is_empty() => (Measure::Busy, busy.round() as u64),
                (Ok(cards), None) if !cards.is_empty() => (Measure::Memory, memory(cards).0),
                _ => {
                    let ended = self
                        .trace
                        .rows()
                        .filter(|row| row.host.as_deref() == Some(host.name.as_str()))
                        .filter(|row| row.ended.is_some() && !row.sampled)
                        .count();
                    (Measure::Ended, ended as u64)
                }
            };
            let (was, samples) = self
                .history
                .entry(host.name.clone())
                .or_insert((measure, VecDeque::new()));
            if *was != measure {
                *was = measure;
                samples.clear();
            }
            if samples.len() == SAMPLES {
                samples.pop_front();
            }
            samples.push_back(sample);
        }
        for row in &mut self.trace.rows {
            row.sampled |= row.ended.is_some();
        }
        self.snapshot = snapshot;
    }

    /// Notes a problem following a log, newest kept.
    pub fn note(&mut self, note: String) {
        if self.notes.len() == 3 {
            self.notes.pop_front();
        }
        self.notes.push_back(note);
    }

    /// Acts on `key`, and returns whether to quit.
    pub fn press(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('p' | ' ') => {
                self.paused = match self.paused.take() {
                    Some(_) => None,
                    None => Some(Box::new((self.clone(), Timestamp::now()))),
                };
            }
            KeyCode::Char('f') => {
                let people = self
                    .trace
                    .rows()
                    .filter(|row| row.user.is_some())
                    .map(|row| row.person(&self.snapshot.people))
                    .collect();
                self.filter.person = next(&people, self.filter.person.take());
            }
            KeyCode::Char('l') => {
                let labels = self
                    .trace
                    .rows()
                    .filter_map(Row::tags)
                    .map(str::to_owned)
                    .chain(self.snapshot.engines.iter().map(|e| e.tags.clone()))
                    .collect();
                self.filter.label = next(&labels, self.filter.label.take());
            }
            KeyCode::Char('h') => {
                let hosts = self.snapshot.hosts.iter().map(|h| h.name.clone()).collect();
                self.filter.host = next(&hosts, self.filter.host.take());
            }
            _ => {}
        }
        false
    }

    fn shows(&self, row: &Row) -> bool {
        let Filter { person, label, host } = &self.filter;
        person.as_ref().is_none_or(|p| row.person(&self.snapshot.people) == *p)
            && label.as_deref().is_none_or(|l| row.tags() == Some(l))
            && host.as_deref().is_none_or(|h| row.host.as_deref() == Some(h))
    }

    /// Draws the screen at `now`: as it was paused, if it is; compact when asked, or when the
    /// terminal is smaller than the full screen needs.
    pub fn draw(&self, frame: &mut Frame, now: Timestamp) {
        let (app, now) = match &self.paused {
            Some(paused) => (&paused.0, paused.1),
            None => (self, now),
        };
        let area = frame.area();
        let paused = self.paused.is_some();
        if self.compact || area.width < 100 || area.height < 30 {
            app.draw_compact(frame, now, paused);
        } else {
            app.draw_full(frame, now, paused);
        }
    }

    fn draw_full(&self, frame: &mut Frame, now: Timestamp, paused: bool) {
        let area = frame.area();
        let engines = self.engine_lines(false);
        let problems = self.problem_lines();
        let top = u16::try_from(engines.len() + problems.len() + 2)
            .unwrap_or(u16::MAX)
            .clamp(3, (area.height / 3).max(3));
        let hosts = u16::try_from(self.snapshot.hosts.len().min(6) + 2).unwrap_or(8);
        let [top_area, trace_area, hosts_area, keys_area] = Layout::vertical([
            Constraint::Length(top),
            Constraint::Min(3),
            Constraint::Length(hosts),
            Constraint::Length(1),
        ])
        .areas(area);
        let title = format!(
            " Lemonnetes ─ {} ─ {} ",
            count(self.snapshot.hosts.len(), "host"),
            count(self.snapshot.engines.len(), "engine")
        );
        let mut corner = vec![Span::from(format!(" {} ", self.clock(now)))];
        if paused {
            corner.insert(0, " paused ".black().on_yellow().bold());
        }
        let block = Block::bordered()
            .title(Line::from(title).bold())
            .title(Line::from(corner).right_aligned());
        frame.render_widget(Paragraph::new([engines, problems].concat()).block(block), top_area);
        let rows = self.request_lines(
            usize::from(trace_area.height.saturating_sub(2)),
            usize::from(trace_area.width.saturating_sub(2)),
            false,
        );
        let filtered = self.filtered();
        let heading = if filtered.is_empty() {
            " Requests ".to_owned()
        } else {
            format!(" Requests: {} ", filtered.join(", "))
        };
        frame.render_widget(Paragraph::new(rows).block(Block::bordered().title(heading)), trace_area);
        let lines = self.host_lines(usize::from(hosts_area.width.saturating_sub(2)), false);
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" Hosts ")),
            hosts_area,
        );
        frame.render_widget(Paragraph::new(self.keys(false)), keys_area);
    }

    /// The screen for a corner of a video: a bar with the clock, the engines, the requests,
    /// which get the most room, the hosts, and the keys, with no borders.
    fn draw_compact(&self, frame: &mut Frame, now: Timestamp, paused: bool) {
        let area = frame.area();
        let mut engines = self.engine_lines(true);
        engines.truncate(3);
        engines.extend(self.problem_lines().into_iter().take(1));
        let hosts = self.host_lines(usize::from(area.width), true);
        let hosts = hosts.into_iter().take(2).collect::<Vec<_>>();
        let [bar_area, engines_area, trace_area, hosts_area, keys_area] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(u16::try_from(engines.len()).unwrap_or(4)),
            Constraint::Min(3),
            Constraint::Length(u16::try_from(hosts.len()).unwrap_or(2)),
            Constraint::Length(1),
        ])
        .areas(area);
        let state = if paused { "PAUSED  " } else { "" };
        let left = format!(
            " Lemonnetes  {}  {}",
            count(self.snapshot.hosts.len(), "host"),
            count(self.snapshot.engines.len(), "engine")
        );
        let right = format!("{state}{} ", self.clock(now));
        let gap = usize::from(area.width).saturating_sub(left.chars().count() + right.chars().count());
        let bar = Line::from(format!("{left}{:gap$}{right}", ""))
            .black()
            .on_yellow()
            .bold();
        frame.render_widget(Paragraph::new(bar), bar_area);
        frame.render_widget(Paragraph::new(engines), engines_area);
        let rows = self.request_lines(usize::from(trace_area.height), usize::from(trace_area.width), true);
        frame.render_widget(Paragraph::new(rows), trace_area);
        frame.render_widget(Paragraph::new(hosts), hosts_area);
        frame.render_widget(Paragraph::new(self.keys(true)), keys_area);
    }

    fn clock(&self, now: Timestamp) -> String {
        now.to_zoned(self.zone.clone()).strftime("%H:%M:%S %Z").to_string()
    }

    fn filtered(&self) -> Vec<&str> {
        [
            self.filter.person.as_deref(),
            self.filter.label.as_deref(),
            self.filter.host.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn problem_lines(&self) -> Vec<Line<'static>> {
        self.snapshot
            .problems
            .iter()
            .chain(&self.notes)
            .map(|p| Line::from(format!(" {p}")).red().bold())
            .collect()
    }

    fn keys(&self, compact: bool) -> Line<'static> {
        let value = |v: &Option<String>| v.clone().unwrap_or_else(|| "all".to_owned());
        let named = |name: &str| {
            if compact { String::new() } else { format!("{name}: ") }
        };
        Line::from(vec![
            " [f]".bold(),
            format!(" {}{}  ", named("person"), value(&self.filter.person)).into(),
            "[l]".bold(),
            format!(" {}{}  ", named("label"), value(&self.filter.label)).into(),
            "[h]".bold(),
            format!(" {}{}  ", named("host"), value(&self.filter.host)).into(),
            "[p]".bold(),
            " pause  ".into(),
            "[q]".bold(),
            " quit".into(),
        ])
    }

    /// Each engine's line: its model, host, and tags, its slots, busy and free, what waits, and
    /// its latest answer's speed.
    fn engine_lines(&self, compact: bool) -> Vec<Line<'static>> {
        let shown: Vec<_> = self
            .snapshot
            .engines
            .iter()
            .filter(|e| self.filter.host.as_ref().is_none_or(|h| e.host == *h))
            .filter(|e| self.filter.label.as_ref().is_none_or(|l| e.tags == *l))
            .collect();
        let width = |of: fn(&super::Engine) -> &str| shown.iter().map(|e| of(e).chars().count()).max().unwrap_or(0);
        let (model, host, tags) = (width(|e| &e.model), width(|e| &e.host), width(|e| &e.tags));
        shown
            .iter()
            .map(|e| {
                let mut spans = vec![Span::from(format!(" {:<model$}", e.model)).bold()];
                if !compact {
                    spans.push(Span::from(format!("  @{:<host$}", e.host)));
                }
                spans.push(Span::from(format!(" {:<tags$} ", e.tags)).cyan().bold());
                let running = e.queue.map(|q| q.running);
                match (running, e.queue.and_then(|q| q.slots)) {
                    (Some(running), Some(slots)) => {
                        let busy = running.min(slots);
                        let dots = |n: u64, dot: &str| dot.repeat(usize::try_from(n).unwrap_or(0));
                        spans.push(Span::from(dots(busy, "●")).green().bold());
                        spans.push(Span::from(dots(slots - busy, "○")));
                    }
                    (Some(running), None) => spans.push(Span::from(format!("{running} running"))),
                    (None, _) => spans.push(Span::from("slots unknown")),
                }
                if let Some(waiting) = e.queue.map(|q| q.waiting).filter(|w| *w > 0) {
                    spans.push(Span::from(format!(" {waiting} waiting")).yellow().bold());
                }
                if let Some(speed) = e.speed.and_then(|s| s.tokens_per_second) {
                    spans.push(Span::from(format!(" {speed:.0} tok/s")));
                }
                if let Some(first) = e
                    .speed
                    .and_then(|s| s.first_token)
                    .filter(|_| !compact)
                    .and_then(|s| std::time::Duration::try_from_secs_f64(s).ok())
                {
                    spans.push(Span::from(format!(", first token {}", live::timing(first))));
                }
                if !e.ready {
                    spans.push(Span::from(" not ready").red().bold());
                }
                Line::from(spans)
            })
            .collect()
    }

    /// The newest requests shown, as many as `height` holds, oldest first.
    fn request_lines(&self, height: usize, width: usize, compact: bool) -> Vec<Line<'static>> {
        let mut shown: Vec<&Row> = self
            .trace
            .rows()
            .rev()
            .filter(|row| self.shows(row))
            .take(height)
            .collect();
        shown.reverse();
        let widest = |of: &dyn Fn(&Row) -> String| shown.iter().map(|row| of(row).chars().count()).max().unwrap_or(0);
        let widths = (
            widest(&|row| row.person(&self.snapshot.people)),
            widest(&|row| row.class.clone().filter(|c| c != "interactive").unwrap_or_default()),
            widest(&|row| wire_label(row)),
        );
        shown
            .into_iter()
            .map(|row| self.request_line(row, widths, width, compact))
            .collect()
    }

    /// A request's line: who sent it, at which class if not a person's own, with which tags, through the gateway to which
    /// engine, and how it ended, or where it is; its person, class on a full screen, and wire's label padded to
    /// `widths`; its route, in a compact line only by its model, shortened to leave how it ended in
    /// `width`.
    fn request_line(
        &self,
        row: &Row,
        (person, class, label): (usize, usize, usize),
        width: usize,
        compact: bool,
    ) -> Line<'static> {
        let at = row
            .opened
            .or(row.ended.as_ref().map(|(at, _)| *at))
            .map_or_else(String::new, |at| {
                at.to_zoned(self.zone.clone()).strftime("%H:%M:%S").to_string()
            });
        let mut spans = vec![
            Span::from(format!(" {at} ")),
            Span::from(format!("{:<person$}", row.person(&self.snapshot.people))).bold(),
        ];
        let shown = row.class.as_deref().filter(|c| *c != "interactive").unwrap_or_default();
        // A compact line has no room to pad a class it doesn't have.
        if compact && !shown.is_empty() {
            spans.push(Span::from(format!(" {shown}")).magenta().bold());
        } else if !compact && class > 0 {
            spans.push(Span::from(format!(" {shown:<class$}")).magenta().bold());
        }
        if compact {
            spans.push(Span::from(format!(" {:<label$} ", wire_label(row))).cyan().bold());
        } else {
            let through = match &row.asked {
                Asked::Tool(tool) => format!("[{tool}]"),
                _ => "[gateway]".to_owned(),
            };
            spans.push(Span::from(format!(" ──{:─<label$}──▶ ", wire_label(row))).cyan().bold());
            spans.push(Span::from(through));
        }
        let route = match (&row.asked, &row.engine) {
            (Asked::Model(model), Some(engine)) => {
                let model = model.as_deref().unwrap_or(engine);
                let (route, wire) = if compact {
                    (format!(" {model}"), "━━━▶")
                } else {
                    (format!(" {model} @{}", row.host.as_deref().unwrap_or("?")), " ━━━━━━▶")
                };
                let ended = row
                    .ended
                    .as_ref()
                    .map_or(0, |_| self.progress(row, None, compact).iter().map(Span::width).sum());
                let room =
                    width.saturating_sub(spans.iter().map(Span::width).sum::<usize>() + wire.chars().count() + ended);
                if route.chars().count() > room {
                    Some(route.chars().take(room.saturating_sub(1)).collect::<String>() + "…")
                } else {
                    Some(route)
                }
            }
            _ => None,
        };
        spans.extend(self.progress(row, route.as_deref(), compact));
        Line::from(spans)
    }

    /// Where a request is, moving along its wire to `route` while it runs, or how it ended.
    fn progress(&self, row: &Row, route: Option<&str>, compact: bool) -> Vec<Span<'static>> {
        let mut spans = Vec::new();
        let wire = if compact { "━━━" } else { " ━━━━━━" };
        let took = row.took().map_or_else(String::new, |t| format!(" {}", live::timing(t)));
        let routed = |spans: &mut Vec<Span<'static>>, wire: Span<'static>| {
            if let Some(route) = route {
                spans.push(wire);
                spans.push(Span::from(route.to_owned()).bold());
            }
        };
        match &row.ended {
            None if route.is_some() => {
                let step = usize::try_from(self.frame).unwrap_or(0) % wire.chars().filter(|c| *c == '━').count();
                let mut moving: Vec<char> = wire.chars().collect();
                let offset = usize::from(wire.starts_with(' '));
                if let Some(at) = moving.get_mut(step + offset) {
                    *at = '●';
                }
                let moving = format!("{}▶", moving.into_iter().collect::<String>());
                routed(&mut spans, Span::from(moving).yellow().bold());
            }
            None => {
                let dots = ["·  ", "·· ", "···"];
                let dots = dots.get(usize::try_from(self.frame % 3).unwrap_or(0)).unwrap_or(&"");
                let model = match (&row.asked, compact) {
                    (Asked::Model(Some(model)), false) => format!(" for {model}"),
                    _ => String::new(),
                };
                spans.push(Span::from(format!(" {dots} waiting{model}")).yellow().bold());
            }
            Some((_, outcome)) => match outcome {
                Outcome::Completed => {
                    routed(&mut spans, Span::from(format!("{wire}▶")).green().bold());
                    spans.push(Span::from(format!(" ✓{took}")).green().add_modifier(Modifier::BOLD));
                }
                Outcome::Allowed => spans.push(Span::from(" ✓ allowed").green().bold()),
                Outcome::Withheld(reason) => {
                    routed(&mut spans, Span::from(format!("{wire}▶")));
                    spans.push(
                        Span::from(format!(" ✗ answer withheld: {}", super::words(reason)))
                            .red()
                            .bold(),
                    );
                }
                Outcome::Delivered(reason) => {
                    routed(&mut spans, Span::from(format!("{wire}▶")));
                    spans.push(
                        Span::from(format!(" ✗ answer sent, then refused: {}", super::words(reason)))
                            .red()
                            .bold(),
                    );
                }
                Outcome::Failed(error) => {
                    routed(&mut spans, Span::from(format!("{wire}▶")));
                    let why = match (&row.denied, error) {
                        (Some(denied), _) => super::words(denied),
                        (None, Some(error)) => format!("failed after{took}: {error}"),
                        (None, None) => format!("failed after{took}"),
                    };
                    spans.push(Span::from(format!(" ✗ {why}")).red().bold());
                }
                Outcome::Refused(reason) => {
                    spans.push(Span::from(format!(" ✗ {}", super::words(reason))).red().bold());
                }
                Outcome::Lost => spans.push(Span::from(" ? its gateway pod stopped").yellow()),
            },
        }
        spans
    }

    /// Each host's line, `width` wide: its GPU use over time, or with no GPU use known, its GPU
    /// memory in use, or on a host with no GPU, the requests that ended there.
    fn host_lines(&self, width: usize, compact: bool) -> Vec<Line<'static>> {
        let name_width = self
            .snapshot
            .hosts
            .iter()
            .map(|h| h.name.chars().count())
            .max()
            .unwrap_or(0)
            .min(if compact { 14 } else { usize::MAX });
        self.snapshot
            .hosts
            .iter()
            .filter(|h| self.filter.host.as_ref().is_none_or(|f| h.name == *f))
            .take(6)
            .map(|host| {
                let samples = self
                    .history
                    .get(&host.name)
                    .map_or_default(|(_, samples)| samples.clone());
                let most = samples.iter().copied().max().unwrap_or(0);
                let (label, top) = match (&host.cards, host.busy) {
                    (Ok(cards), busy) if !cards.is_empty() => {
                        let (used, total) = memory(cards);
                        let unit = if compact { "G" } else { " GiB" };
                        let memory = format!("{} / {}{unit}", gib(used), gib(total));
                        match busy {
                            Some(busy) if compact => (format!("GPU {busy:.0}%, {memory}"), 100),
                            Some(busy) => (format!("GPU {busy:.0}% busy, {memory}"), 100),
                            None => (format!("GPU {memory}"), total),
                        }
                    }
                    (Ok(_), _) => {
                        let ended = samples.back().copied().unwrap_or(0);
                        let ended = count(usize::try_from(ended).unwrap_or(usize::MAX), "request");
                        if compact {
                            (format!("no GPU, {ended}"), most)
                        } else {
                            let refresh = super::REFRESH.as_secs();
                            (format!("no GPU; {ended} ended in {refresh} s"), most)
                        }
                    }
                    (Err(e), _) => (format!("GPU unknown, {e}"), most),
                };
                let name: String = host.name.chars().take(name_width).collect();
                let bars_width = width
                    .saturating_sub(name_width + label.chars().count() + 4)
                    .min(SAMPLES);
                let mut spans = vec![Span::from(format!(" {name:<name_width$} ")).bold()];
                if !host.ready {
                    spans.push(Span::from("not ready ").red().bold());
                }
                spans.push(Span::from(bars(&samples, top, bars_width)).green().bold());
                spans.push(Span::from(format!(" {label}")));
                Line::from(spans)
            })
            .collect()
    }
}

/// What a request's wire is labeled with: its key's tags, through `/mcp` for a tool.
fn wire_label(row: &Row) -> String {
    match (&row.asked, row.tags()) {
        (Asked::Tool(_) | Asked::Tools | Asked::Unmatched, Some(tags)) => format!("/mcp {tags}"),
        (_, Some(tags)) => tags.to_owned(),
        (_, None) => "?".to_owned(),
    }
}

/// The value after `current` among `values`, or none past the last, so a key cycles through all.
fn next(values: &BTreeSet<String>, current: Option<String>) -> Option<String> {
    match current {
        None => values.iter().next().cloned(),
        Some(current) => values.range(current..).nth(1).cloned(),
    }
}

fn count(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// The GPU memory in use, and in all, in bytes, of each card's larger pool: GTT on an APU whose
/// VRAM is the smaller, and VRAM otherwise.
fn memory(cards: &[Card]) -> (u64, u64) {
    cards
        .iter()
        .filter_map(|card| {
            [card.vram, card.gtt]
                .into_iter()
                .flatten()
                .max_by_key(|pool| pool.total)
        })
        .fold((0, 0), |(used, total), pool| (used + pool.used, total + pool.total))
}

fn gib(bytes: u64) -> String {
    let tenths = bytes.saturating_mul(10).saturating_add(1 << 29) >> 30;
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// The last `width` of `samples` as bars, each of eight heights, full at `top`.
fn bars(samples: &VecDeque<u64>, top: u64, width: usize) -> String {
    let skip = samples.len().saturating_sub(width);
    let drawn: String = samples
        .iter()
        .skip(skip)
        .map(|&sample| {
            let level = sample
                .min(top)
                .saturating_mul(7)
                .checked_div(top)
                .and_then(|level| usize::try_from(level).ok())
                .unwrap_or(0);
            BARS.get(level).copied().unwrap_or(' ')
        })
        .collect();
    format!("{drawn:<width$}")
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::cluster::live::{Queue, parse_lemonade, parse_lemonade_metrics};
    use crate::cmd::watch::tests::{LOG, people};
    use crate::cmd::watch::{Engine, Host};

    const POD: &str = "lemonade-gateway-0";

    fn at(time: &str) -> Timestamp {
        format!("2026-12-19T{time}Z").parse().unwrap()
    }

    fn shown(app: &App, now: Timestamp) -> String {
        shown_at(app, now, (110, 32))
    }

    fn shown_at(app: &App, now: Timestamp, (width, height): (u16, u16)) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| app.draw(frame, now)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                let line: String = (0..buffer.area.width).map(|x| buffer[(x, y)].symbol()).collect();
                line.trim_end().to_owned() + "\n"
            })
            .collect()
    }

    /// The kind cluster the log came from, with alice's engine running `running` requests, and its
    /// speed and GPU use as the gateway relayed its Lemonade's metrics; and a Strix Halo host, its
    /// GPU memory as its Lemonade's pod read it.
    fn snapshot(running: u64) -> Snapshot {
        let strix_halo = parse_lemonade(include_str!("../../../tests/fixtures/lemonade-strix-halo.txt")).unwrap();
        let (speeds, busy) =
            parse_lemonade_metrics(include_str!("../../../tests/fixtures/gateway-lemonade-metrics.txt"));
        let queue = |slots, running| {
            Some(Queue {
                slots: Some(slots),
                running,
                waiting: 0,
                longest_wait: None,
            })
        };
        Snapshot {
            hosts: vec![
                Host {
                    name: "host-1".to_owned(),
                    ready: true,
                    cards: Ok(strix_halo.cards),
                    busy: None,
                },
                Host {
                    name: "l8s-watch-control-plane".to_owned(),
                    ready: true,
                    cards: Ok(Vec::new()),
                    busy: busy.get("lemonade-lemonade").copied(),
                },
            ],
            engines: vec![
                Engine {
                    host: "host-1".to_owned(),
                    model: "Qwen3.6-35B-A3B".to_owned(),
                    tags: "public".to_owned(),
                    ready: true,
                    queue: queue(2, 0),
                    speed: None,
                    service: Some("lemonade-lemonade-host-1".to_owned()),
                },
                Engine {
                    host: "l8s-watch-control-plane".to_owned(),
                    model: "Qwen3-0.6B".to_owned(),
                    tags: "finance".to_owned(),
                    ready: true,
                    queue: queue(4, running),
                    speed: speeds.get("lemonade-finance-5304c89c").copied(),
                    service: Some("lemonade-lemonade".to_owned()),
                },
            ],
            people: people(),
            problems: Vec::new(),
            gateways: Ok(BTreeSet::from([POD.to_owned()])),
        }
    }

    #[test]
    fn requests_in_flight_move_along_their_wire_and_settle_with_their_outcome() {
        let mut app = App::new(snapshot(0), TimeZone::UTC);
        let lines: Vec<&str> = LOG.lines().collect();
        for line in &lines[..9] {
            app.trace.take(POD, line);
        }
        app.refresh(snapshot(3));
        app.frame = 2;
        crate::plan::golden("watch-in-flight", &shown(&app, at("03:47:20.4")));
        assert!(!shown_at(&app, at("03:47:20.4"), (99, 32)).contains('┌'));
        assert!(!shown_at(&app, at("03:47:20.4"), (110, 29)).contains('┌'));

        for line in &lines[9..] {
            app.trace.take(POD, line);
        }
        app.refresh(snapshot(0));
        app.refresh(snapshot(0));
        let settled = shown(&app, at("03:47:24"));
        crate::plan::golden("watch-settled", &settled);
        // Each row says its class, so an agent's request stands apart from a person's.
        let row = |at: &str| {
            settled
                .lines()
                .find(|line| line.starts_with(&format!("│ {at} ")))
                .unwrap_or_default()
        };
        assert!(row("03:47:23").contains(" agent "), "{settled}");
        assert!(!row("03:47:20").contains("interactive"), "{settled}");
    }

    #[test]
    fn a_wide_class_column_shortens_the_route_before_it_clips_how_a_request_ended() {
        let mut app = App::new(snapshot(0), TimeZone::UTC);
        let log = LOG.replace("\"l8s.class\":\"agent\"", "\"l8s.class\":\"background\"");
        for line in log.lines() {
            app.trace.take(POD, line);
        }
        app.refresh(snapshot(0));
        app.refresh(snapshot(0));
        let settled = shown(&app, at("03:47:24"));
        assert!(settled.contains(" background "), "{settled}");
        assert!(settled.contains("✗ failed after 1.44s"), "{settled}");
        assert!(settled.contains("✓ 93ms"), "{settled}");
    }

    #[test]
    fn a_small_terminal_pads_no_row_for_a_class_it_doesnt_have() {
        let mut app = App::new(snapshot(0), TimeZone::UTC);
        let log = LOG.replace("\"l8s.class\":\"agent\"", "\"l8s.class\":\"background\"");
        for line in log.lines() {
            app.trace.take(POD, line);
        }
        app.refresh(snapshot(0));
        app.refresh(snapshot(0));
        let small = shown_at(&app, at("03:47:24"), (60, 18));
        assert!(small.contains(" background "), "{small}");
        let refused: Vec<&str> = small.lines().filter(|line| line.contains(" ✗ no engine")).collect();
        assert!(!refused.is_empty(), "{small}");
        for line in refused {
            assert!(line.trim_end().ends_with("✗ no engine at the key's tags"), "{small}");
        }
    }

    #[test]
    fn a_small_terminal_or_compact_gets_the_requests_first_with_short_lines() {
        let mut app = App::new(snapshot(0), TimeZone::UTC);
        for line in LOG.lines().take(16) {
            app.trace.take(POD, line);
        }
        app.refresh(snapshot(1));
        app.frame = 1;
        let small = shown_at(&app, at("03:47:22.5"), (60, 18));
        crate::plan::golden("watch-compact", &small);
        assert!(small.lines().all(|line| line.chars().count() <= 60));
        assert_ne!(shown(&app, at("03:47:22.5")), small);
        app.compact = true;
        let forced = shown_at(&app, at("03:47:22.5"), (110, 32));
        assert!(forced.starts_with(" Lemonnetes  2 hosts  2 engines"), "{forced}");
        assert!(!forced.contains('┌'), "{forced}");
    }

    #[test]
    fn a_request_read_after_the_refresh_it_ended_before_counts_once_at_the_next() {
        let host = |app: &App| {
            shown(app, at("03:47:40"))
                .lines()
                .find(|line| line.contains("no GPU"))
                .unwrap()
                .trim_end_matches(['│', ' '])
                .to_owned()
        };
        let mut app = App::new(snapshot(0), TimeZone::UTC);
        app.refresh(snapshot(0));
        for line in LOG.lines().take(3) {
            app.trace.take(POD, line);
        }
        app.refresh(snapshot(0));
        assert!(host(&app).ends_with("no GPU; 1 request ended in 2 s"), "{}", host(&app));
        app.refresh(snapshot(0));
        assert!(
            host(&app).ends_with("no GPU; 0 requests ended in 2 s"),
            "{}",
            host(&app)
        );
    }

    #[test]
    fn a_host_s_sparkline_starts_again_when_what_it_samples_changes() {
        let busy = |busy| {
            let mut snapshot = snapshot(0);
            snapshot.hosts[0].busy = busy;
            snapshot
        };
        let mut app = App::new(busy(Some(37.0)), TimeZone::UTC);
        app.refresh(busy(None));
        app.refresh(busy(Some(40.0)));
        let host = shown(&app, at("03:47:40"))
            .lines()
            .find(|line| line.starts_with("│ host-1 "))
            .unwrap()
            .to_owned();
        assert!(host.contains(" ▃ ") && host.contains("GPU 40% busy"), "{host}");
    }

    #[test]
    fn a_compact_line_shortens_a_long_model_to_keep_how_its_request_ended() {
        let mut app = App::new(snapshot(0), TimeZone::UTC);
        for line in LOG.lines().take(17) {
            app.trace.take(POD, &line.replace("Qwen3-0.6B", "Qwen3.6-35B-A3B-GGUF"));
        }
        let small = shown_at(&app, at("03:47:24"), (60, 18));
        let failed = small.lines().find(|line| line.contains(" 03:47:21 alice finance ━"));
        assert!(
            failed.is_some_and(|line| line.contains(" Qwen3.6") && line.ends_with(" ✗ failed after 1.44s")),
            "{small}"
        );
    }

    #[test]
    fn a_tool_call_let_through_shows_as_allowed_with_no_time() {
        let mut app = App::new(snapshot(0), TimeZone::UTC);
        let call = serde_json::json!({
            "timestamp": "2026-12-19T03:48:00.000100Z",
            "level": "INFO",
            "fields": {
                "event.name": "l8s.decision",
                "l8s.action": "tool_call",
                "l8s.decision": "allow",
                "user.id": "aae58171-e659-4133-98d0-5cc7376fb90f",
                "gen_ai.conversation.id": "4865b5df-ed8e-4287-9ad3-a035242eabf5",
                "l8s.label": "finance",
                "gen_ai.tool.name": "runner",
            },
            "target": "audit",
        });
        app.trace.take(POD, &call.to_string());
        app.trace.admit();
        assert_eq!(app.trace.admit().len(), 1);
        let screen = shown(&app, at("03:48:01"));
        let line = screen.lines().find(|line| line.contains("[runner]"));
        assert!(
            line.is_some_and(|line| line.trim_end_matches(['│', ' ']).ends_with("[runner] ✓ allowed")),
            "{screen}"
        );
    }

    #[test]
    fn keys_show_one_person_s_requests_pause_the_screen_and_quit() {
        let mut app = App::new(snapshot(0), TimeZone::UTC);
        for line in LOG.lines() {
            app.trace.take(POD, line);
        }
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        assert!(!app.press(key('f')));
        assert_eq!(app.filter.person.as_deref(), Some("alice"));
        assert!(!app.press(key('f')));
        assert_eq!(app.filter.person.as_deref(), Some("bob"));
        crate::plan::golden("watch-bob", &shown(&app, at("03:47:24")));
        assert!(!app.press(key('f')));
        assert_eq!(app.filter.person, None);

        assert!(!app.press(key('p')));
        let paused = shown(&app, at("03:47:24"));
        assert!(paused.contains(" paused "), "{paused}");
        let mut later = App::new(snapshot(0), TimeZone::UTC);
        later.trace.take(POD, LOG.lines().next().unwrap());
        app.trace = later.trace;
        assert_eq!(shown(&app, at("03:50:00")), paused);
        assert!(!app.press(key('p')));
        assert!(!shown(&app, at("03:47:24")).contains(" paused "));

        let mut released = key('q');
        released.kind = KeyEventKind::Release;
        assert!(!app.press(released));
        assert!(app.press(key('q')));
        assert!(app.press(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));
    }
}
