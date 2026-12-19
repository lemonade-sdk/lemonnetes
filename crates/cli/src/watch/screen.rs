//! `l8s watch`'s screen: the engines and their slots, the requests as they go, and each host's GPU
//! memory, or its requests, over time.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use k8s_openapi::jiff::Timestamp;
use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};

use super::{Asked, Outcome, Row, SAMPLES, Snapshot, Trace};
use crate::live::{self, Card};

const BARS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// Which requests and engines show: all, or one person's, one label's, or one host's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Filter {
    person: Option<String>,
    label: Option<String>,
    host: Option<String>,
}

/// What the screen shows, and what it's kept to show next.
#[derive(Debug, Clone)]
pub struct App {
    pub snapshot: Snapshot,
    pub trace: Trace,
    /// Counts the frames drawn, which move the requests in flight along.
    pub frame: u64,
    /// Each host's samples, oldest first: its GPU memory in use, in bytes, or with no GPU memory
    /// known, the requests that ended there since the refresh before.
    history: BTreeMap<String, VecDeque<u64>>,
    refreshed: Timestamp,
    filter: Filter,
    /// The screen as it was when paused, drawn until unpaused.
    paused: Option<Box<(App, Timestamp)>>,
    notes: VecDeque<String>,
}

impl App {
    pub fn new(snapshot: Snapshot, now: Timestamp) -> Self {
        let mut app = Self {
            snapshot: Snapshot::default(),
            trace: Trace::default(),
            frame: 0,
            history: BTreeMap::new(),
            refreshed: now,
            filter: Filter::default(),
            paused: None,
            notes: VecDeque::new(),
        };
        app.refresh_at(snapshot, now);
        app
    }

    pub fn refresh(&mut self, snapshot: Snapshot) {
        self.refresh_at(snapshot, Timestamp::now());
    }

    /// Takes a new `snapshot`, read at `now`, and samples each host's sparkline.
    fn refresh_at(&mut self, snapshot: Snapshot, now: Timestamp) {
        for host in &snapshot.hosts {
            let sample = match &host.cards {
                Ok(cards) if !cards.is_empty() => memory(cards).0,
                _ => self
                    .trace
                    .rows()
                    .filter(|row| row.host.as_deref() == Some(host.name.as_str()))
                    .filter_map(|row| row.ended.as_ref())
                    .filter(|(at, _)| *at > self.refreshed && *at <= now)
                    .count() as u64,
            };
            let samples = self.history.entry(host.name.clone()).or_default();
            if samples.len() == SAMPLES {
                samples.pop_front();
            }
            samples.push_back(sample);
        }
        self.refreshed = now;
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
        let Filter {
            person,
            label,
            host,
        } = &self.filter;
        person
            .as_ref()
            .is_none_or(|p| row.person(&self.snapshot.people) == *p)
            && label.as_deref().is_none_or(|l| row.tags() == Some(l))
            && host
                .as_deref()
                .is_none_or(|h| row.host.as_deref() == Some(h))
    }

    /// Draws the screen at `now`: as it was paused, if it is.
    pub fn draw(&self, frame: &mut Frame, now: Timestamp) {
        let (app, now) = match &self.paused {
            Some(paused) => (&paused.0, paused.1),
            None => (self, now),
        };
        app.draw_live(frame, now, self.paused.is_some());
    }

    fn draw_live(&self, frame: &mut Frame, now: Timestamp, paused: bool) {
        let area = frame.area();
        let engines = self.engine_lines();
        let problems: Vec<Line> = self
            .snapshot
            .problems
            .iter()
            .chain(&self.notes)
            .map(|p| Line::from(p.clone()).red())
            .collect();
        let top = u16::try_from(engines.len() + problems.len() + 2)
            .unwrap_or(u16::MAX)
            .clamp(3, (area.height / 3).max(3));
        let hosts = u16::try_from(self.snapshot.hosts.len().min(6) + 2).unwrap_or(8);
        let [top_area, trace_area, spark_area, keys_area] = Layout::vertical([
            Constraint::Length(top),
            Constraint::Min(3),
            Constraint::Length(hosts),
            Constraint::Length(1),
        ])
        .areas(area);

        let clock = now.strftime("%H:%M:%S UTC").to_string();
        let title = format!(
            " Lemonnetes ─ {} ─ {} ",
            count(self.snapshot.hosts.len(), "host"),
            count(self.snapshot.engines.len(), "engine")
        );
        let corner = if paused {
            Line::from(vec![
                " paused ".black().on_yellow(),
                format!(" {clock} ").into(),
            ])
        } else {
            Line::from(format!(" {clock} "))
        };
        let block = Block::bordered()
            .title(Line::from(title).bold())
            .title(corner.right_aligned());
        frame.render_widget(
            Paragraph::new([engines, problems].concat()).block(block),
            top_area,
        );

        let height = usize::from(trace_area.height.saturating_sub(2));
        let mut shown: Vec<&Row> = self
            .trace
            .rows()
            .rev()
            .filter(|row| self.shows(row))
            .take(height)
            .collect();
        shown.reverse();
        let widths = (
            shown
                .iter()
                .map(|row| row.person(&self.snapshot.people).chars().count())
                .max()
                .unwrap_or(0),
            shown
                .iter()
                .map(|row| wire_label(row).chars().count())
                .max()
                .unwrap_or(0),
        );
        let rows: Vec<Line> = shown
            .into_iter()
            .map(|row| self.request_line(row, widths))
            .collect();
        let filtered = [
            self.filter.person.as_deref(),
            self.filter.label.as_deref(),
            self.filter.host.as_deref(),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
        let heading = if filtered.is_empty() {
            " Requests ".to_owned()
        } else {
            format!(" Requests: {} ", filtered.join(", "))
        };
        frame.render_widget(
            Paragraph::new(rows).block(Block::bordered().title(heading)),
            trace_area,
        );

        self.draw_hosts(frame, spark_area);

        let value = |v: &Option<String>| v.clone().unwrap_or_else(|| "all".to_owned());
        let keys = Line::from(vec![
            " [f]".bold(),
            format!(" person: {}  ", value(&self.filter.person)).into(),
            "[l]".bold(),
            format!(" label: {}  ", value(&self.filter.label)).into(),
            "[h]".bold(),
            format!(" host: {}  ", value(&self.filter.host)).into(),
            "[p]".bold(),
            " pause  ".into(),
            "[q]".bold(),
            " quit".into(),
        ]);
        frame.render_widget(Paragraph::new(keys), keys_area);
    }

    /// Each engine's line: its model, host, tags, and slots, busy and free, and what waits.
    fn engine_lines(&self) -> Vec<Line<'static>> {
        let shown: Vec<_> = self
            .snapshot
            .engines
            .iter()
            .filter(|e| self.filter.host.as_ref().is_none_or(|h| e.host == *h))
            .filter(|e| self.filter.label.as_ref().is_none_or(|l| e.tags == *l))
            .collect();
        let width = |of: fn(&super::Engine) -> &str| {
            shown
                .iter()
                .map(|e| of(e).chars().count())
                .max()
                .unwrap_or(0)
        };
        let (model, host, tags) = (width(|e| &e.model), width(|e| &e.host), width(|e| &e.tags));
        shown
            .iter()
            .map(|e| {
                let mut spans = vec![
                    Span::from(format!(" {:<model$}", e.model)).bold(),
                    Span::from(format!("  @{:<host$}", e.host)),
                    Span::from(format!("  {:<tags$}  ", e.tags)).cyan(),
                ];
                let running = e.queue.map(|q| q.running);
                match (running, e.slots) {
                    (Some(running), Some(slots)) => {
                        let busy = running.min(slots);
                        spans.push(
                            Span::from("●".repeat(usize::try_from(busy).unwrap_or(0))).green(),
                        );
                        spans.push(
                            Span::from("○".repeat(usize::try_from(slots - busy).unwrap_or(0)))
                                .dark_gray(),
                        );
                    }
                    (Some(running), None) => spans.push(Span::from(format!("{running} running"))),
                    (None, _) => spans.push(Span::from("slots unknown").dark_gray()),
                }
                if let Some(waiting) = e.queue.map(|q| q.waiting).filter(|w| *w > 0) {
                    spans.push(Span::from(format!("  {waiting} waiting")).yellow());
                }
                if !e.ready {
                    spans.push(Span::from("  not ready").red());
                }
                Line::from(spans)
            })
            .collect()
    }

    /// A request's line: who sent it, with which tags, through the gateway to which engine, and
    /// how it ended, or where it is.
    /// A request's line, its person and its wire's label padded to `widths`.
    fn request_line(&self, row: &Row, (person, label): (usize, usize)) -> Line<'static> {
        let at = row
            .opened
            .or(row.ended.as_ref().map(|(at, _)| *at))
            .map_or_else(String::new, |at| at.strftime("%H:%M:%S").to_string());
        let through = match &row.asked {
            Asked::Tool(tool) => format!("[{tool}]"),
            _ => "[gateway]".to_owned(),
        };
        let mut spans = vec![
            Span::from(format!(" {at} ")).dark_gray(),
            Span::from(format!("{:<person$}", row.person(&self.snapshot.people))).bold(),
            Span::from(format!(" ──{:─<label$}──▶ ", wire_label(row))).cyan(),
            Span::from(through),
        ];
        let route = match (&row.asked, &row.engine) {
            (Asked::Model(model), Some(engine)) => Some(format!(
                " {} @{}",
                model.as_deref().unwrap_or(engine),
                row.host.as_deref().unwrap_or("?")
            )),
            _ => None,
        };
        let took = row
            .took()
            .map_or_else(String::new, |t| format!(" {}", live::wait(t)));
        let refused = |reason: &str| Span::from(format!(" ✗ {}", super::words(reason))).red();
        match &row.ended {
            None => {
                if let Some(route) = route {
                    let step = usize::try_from(self.frame % 6).unwrap_or(0);
                    let mut wire: Vec<char> = "━━━━━━".chars().collect();
                    if let Some(at) = wire.get_mut(step) {
                        *at = '●';
                    }
                    spans.push(
                        Span::from(format!(" {}▶", wire.into_iter().collect::<String>())).yellow(),
                    );
                    spans.push(Span::from(route).bold());
                } else {
                    let dots = ["·  ", "·· ", "···"];
                    let dots = dots
                        .get(usize::try_from(self.frame % 3).unwrap_or(0))
                        .unwrap_or(&"");
                    let model = match &row.asked {
                        Asked::Model(Some(model)) => format!(" for {model}"),
                        _ => String::new(),
                    };
                    spans.push(Span::from(format!(" {dots} waiting{model}")).yellow());
                }
            }
            Some((_, outcome)) => match outcome {
                Outcome::Completed | Outcome::Allowed => {
                    if let Some(route) = route {
                        spans.push(Span::from(" ━━━━━━▶").green());
                        spans.push(Span::from(route));
                    }
                    spans.push(
                        Span::from(format!("  ✓{took}"))
                            .green()
                            .add_modifier(Modifier::BOLD),
                    );
                }
                Outcome::Withheld(reason) => {
                    if let Some(route) = route {
                        spans.push(Span::from(" ━━━━━━▶"));
                        spans.push(Span::from(route));
                    }
                    spans.push(
                        Span::from(format!("  ✗ answer withheld: {}", super::words(reason))).red(),
                    );
                }
                Outcome::Failed(error) => {
                    if let Some(route) = route {
                        spans.push(Span::from(" ━━━━━━▶"));
                        spans.push(Span::from(route));
                    }
                    let why = match (&row.denied, error) {
                        (Some(denied), _) => super::words(denied),
                        (None, Some(error)) => format!("failed after{took}: {error}"),
                        (None, None) => format!("failed after{took}"),
                    };
                    spans.push(Span::from(format!("  ✗ {why}")).red());
                }
                Outcome::Refused(reason) => spans.push(refused(reason)),
                Outcome::Lost => spans.push(Span::from(" ? its gateway pod stopped").dark_gray()),
            },
        }
        Line::from(spans)
    }

    /// Each host's GPU memory in use over time, or the requests that ended there.
    fn draw_hosts(&self, frame: &mut Frame, area: Rect) {
        let name_width = self
            .snapshot
            .hosts
            .iter()
            .map(|h| h.name.chars().count())
            .max()
            .unwrap_or(0);
        let lines: Vec<Line> = self
            .snapshot
            .hosts
            .iter()
            .filter(|h| self.filter.host.as_ref().is_none_or(|f| h.name == *f))
            .take(6)
            .map(|host| {
                let samples = self.history.get(&host.name).cloned().unwrap_or_default();
                let (label, top) = match &host.cards {
                    Ok(cards) if !cards.is_empty() => {
                        let (used, total) = memory(cards);
                        (format!("GPU {} / {} GiB", gib(used), gib(total)), total)
                    }
                    Ok(_) => (
                        format!(
                            "no GPU; {} ended in {} s",
                            count(
                                usize::try_from(samples.back().copied().unwrap_or(0))
                                    .unwrap_or(usize::MAX),
                                "request"
                            ),
                            super::REFRESH.as_secs()
                        ),
                        samples.iter().copied().max().unwrap_or(0),
                    ),
                    Err(e) => (
                        format!("GPU memory unknown, {e}"),
                        samples.iter().copied().max().unwrap_or(0),
                    ),
                };
                let width = usize::from(area.width)
                    .saturating_sub(name_width + label.chars().count() + 8)
                    .min(SAMPLES);
                let mut spans = vec![Span::from(format!(" {:<name_width$} ", host.name)).bold()];
                if !host.ready {
                    spans.push(Span::from("not ready ").red());
                }
                spans.push(Span::from(bars(&samples, top, width)).green());
                spans.push(Span::from(format!(" {label}")));
                Line::from(spans)
            })
            .collect();
        frame.render_widget(
            Paragraph::new(lines).block(Block::bordered().title(" Hosts ")),
            area,
        );
    }
}

/// What a request's wire is labeled with: its key's tags, through `/mcp` for a tool.
fn wire_label(row: &Row) -> String {
    match (&row.asked, row.tags()) {
        (Asked::Key, _) => "key".to_owned(),
        (Asked::Tool(_) | Asked::Tools, Some(tags)) => format!("/mcp {tags}"),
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
        .fold((0, 0), |(used, total), pool| {
            (used + pool.used, total + pool.total)
        })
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
    use crate::live::{Queue, parse_lemonade};
    use crate::watch::tests::{LOG, people};
    use crate::watch::{Engine, Host};

    const POD: &str = "lemonade-gateway-0";

    fn at(time: &str) -> Timestamp {
        format!("2026-12-19T{time}Z").parse().unwrap()
    }

    fn shown(app: &App, now: Timestamp) -> String {
        let mut terminal = Terminal::new(TestBackend::new(110, 22)).unwrap();
        terminal.draw(|frame| app.draw(frame, now)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                let line: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                line.trim_end().to_owned() + "\n"
            })
            .collect()
    }

    /// The kind cluster the log came from, with alice's engine running `running` requests, and a
    /// Strix Halo host, its GPU memory as its Lemonade's pod read it.
    fn snapshot(running: u64) -> Snapshot {
        let strix_halo =
            parse_lemonade(include_str!("../../tests/fixtures/lemonade-strix-halo.txt")).unwrap();
        let queue = |running| {
            Some(Queue {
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
                },
                Host {
                    name: "l8s-watch-control-plane".to_owned(),
                    ready: true,
                    cards: Ok(Vec::new()),
                },
            ],
            engines: vec![
                Engine {
                    host: "host-1".to_owned(),
                    model: "Qwen3.6-35B-A3B".to_owned(),
                    tags: "public".to_owned(),
                    ready: true,
                    slots: Some(2),
                    queue: queue(0),
                },
                Engine {
                    host: "l8s-watch-control-plane".to_owned(),
                    model: "Qwen3-0.6B".to_owned(),
                    tags: "finance".to_owned(),
                    ready: true,
                    slots: Some(4),
                    queue: queue(running),
                },
            ],
            people: people(),
            problems: Vec::new(),
            gateways: BTreeSet::from([POD.to_owned()]),
        }
    }

    #[test]
    fn requests_in_flight_move_along_their_wire_and_settle_with_their_outcome() {
        let mut app = App::new(snapshot(0), at("03:47:18"));
        let lines: Vec<&str> = LOG.lines().collect();
        for line in &lines[..9] {
            app.trace.take(POD, line);
        }
        app.refresh_at(snapshot(3), at("03:47:20.35"));
        app.frame = 2;
        crate::plan::golden("watch-in-flight", &shown(&app, at("03:47:20.4")));

        for line in &lines[9..] {
            app.trace.take(POD, line);
        }
        app.refresh_at(snapshot(0), at("03:47:22"));
        app.refresh_at(snapshot(0), at("03:47:24"));
        crate::plan::golden("watch-settled", &shown(&app, at("03:47:24")));
    }

    #[test]
    fn keys_show_one_person_s_requests_pause_the_screen_and_quit() {
        let mut app = App::new(snapshot(0), at("03:47:18"));
        for line in LOG.lines() {
            app.trace.take(POD, line);
        }
        let key = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
        while app.filter.person.as_deref() != Some("bob") {
            assert!(!app.press(key('f')));
        }
        crate::plan::golden("watch-bob", &shown(&app, at("03:47:24")));
        assert!(!app.press(key('f')));
        assert_eq!(app.filter.person, None);

        assert!(!app.press(key('p')));
        let paused = shown(&app, at("03:47:24"));
        assert!(paused.contains(" paused "), "{paused}");
        let mut later = App::new(snapshot(0), at("03:47:18"));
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
