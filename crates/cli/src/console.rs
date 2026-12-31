//! What a long l8s command shows on the terminal: by default, one line per stage, which spins with
//! the time it's taken and how far along it is, then ends in a check mark and its duration; with
//! `--verbose`, each step and each command's output, as they run. Either way, the steps and the
//! commands' output go to a log file, whose last lines a failure shows.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use k8s_openapi::jiff::Timestamp;

use crate::cluster::live;
use crate::progress::lock;

/// How many of the log's last lines a failure shows.
const TAIL: usize = 20;
/// How often the stage line on a terminal turns its spinner.
const TICK: Duration = Duration::from_millis(120);

/// A stage of a long command, as it's under way and once it's done, such as `Installing K3s` and
/// `Installed K3s`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stage {
    pub doing: String,
    pub done: String,
}

impl Stage {
    pub fn new(doing: impl Into<String>, done: impl Into<String>) -> Self {
        Self {
            doing: doing.into(),
            done: done.into(),
        }
    }

    /// The stage that installs `what`, such as `K3s v1.37.2`.
    pub fn install(what: impl std::fmt::Display) -> Self {
        Self::new(format!("Installing {what}"), format!("Installed {what}"))
    }
}

/// The marks a stage line shows: a spinner, and a check mark or a cross at its end. Windows's
/// console fonts lack Braille and the check mark, so there they're ASCII and the square root.
struct Glyphs {
    spinner: &'static [char],
    done: char,
    failed: char,
}

const GLYPHS: Glyphs = if cfg!(windows) {
    Glyphs {
        spinner: &['-', '\\', '|', '/'],
        done: '√',
        failed: 'x',
    }
} else {
    Glyphs {
        spinner: &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'],
        done: '✓',
        failed: '✗',
    }
};

/// The stage under way, from when it began, with how far along it is.
struct Current {
    stage: Stage,
    began: Instant,
    detail: Option<String>,
    summary: Option<String>,
}

/// The stage lines a long command shows on `out`: on a terminal, one line it redraws; elsewhere,
/// such as in CI's logs, a line as each stage begins and one as it ends.
pub struct Stages<W: Write> {
    out: W,
    terminal: bool,
    current: Option<Current>,
    drawn: usize,
    frame: usize,
    paused: bool,
    width: usize,
}

impl<W: Write> Stages<W> {
    pub fn new(out: W, terminal: bool) -> Self {
        Self {
            out,
            terminal,
            current: None,
            drawn: 0,
            frame: 0,
            paused: false,
            width: if terminal { crate::progress::width() } else { 0 },
        }
    }

    /// Ends the stage under way, if any, with its check mark, and begins `stage`.
    pub fn begin(&mut self, stage: Stage) {
        if self.current.as_ref().is_some_and(|current| current.stage == stage) {
            return;
        }
        self.finish();
        if !self.terminal {
            let _ = writeln!(self.out, "  {}", stage.doing);
        }
        self.current = Some(Current {
            stage,
            began: Instant::now(),
            detail: None,
            summary: None,
        });
        self.draw();
    }

    /// Says how far along the stage is, such as a download's bytes.
    pub fn detail(&mut self, detail: &str) {
        // A reason from a log or an event may hold a carriage return or a newline, which would
        // break the line a terminal redraws.
        let detail: String = detail.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        if let Some(current) = &mut self.current {
            current.detail = Some(detail);
        }
        self.draw();
    }

    /// Says what the stage found, which its check mark's line shows after it, such as how much
    /// the download fetches.
    pub fn summary(&mut self, summary: &str) {
        if let Some(current) = &mut self.current {
            current.summary = Some(summary.to_owned());
        }
    }

    /// Turns the spinner, on a terminal.
    pub fn tick(&mut self) {
        self.frame = (self.frame + 1) % GLYPHS.spinner.len();
        self.draw();
    }

    /// Ends the stage under way with a check mark and how long it took.
    pub fn finish(&mut self) {
        self.end(GLYPHS.done, true);
    }

    /// Ends the stage under way with a cross and how long it ran.
    pub fn fail(&mut self) {
        self.end(GLYPHS.failed, false);
    }

    /// Prints `line`, which stays, above the stage line.
    pub fn note(&mut self, line: &str) {
        self.clear();
        let _ = writeln!(self.out, "{line}");
        self.draw();
    }

    /// Clears the stage line and stops drawing it, as while sudo asks for a password.
    pub fn pause(&mut self) {
        self.clear();
        self.paused = true;
    }

    /// Draws the stage line again.
    pub fn resume(&mut self) {
        self.paused = false;
        self.draw();
    }

    pub fn under_way(&self) -> bool {
        self.current.is_some()
    }

    fn end(&mut self, mark: char, done: bool) {
        let Some(current) = self.current.take() else {
            return;
        };
        self.clear();
        let mut said = if done { current.stage.done } else { current.stage.doing };
        if let (true, Some(summary)) = (done, current.summary) {
            said = format!("{said} ({summary})");
        }
        let _ = writeln!(self.out, "{mark} {said}   {}", live::wait(current.began.elapsed()));
        let _ = self.out.flush();
    }

    fn clear(&mut self) {
        if self.terminal && self.drawn > 0 {
            let _ = write!(self.out, "\r{}\r", " ".repeat(self.drawn));
            let _ = self.out.flush();
            self.drawn = 0;
        }
    }

    /// Draws the stage line, on a terminal, within its width.
    fn draw(&mut self) {
        let (true, false, Some(current)) = (self.terminal, self.paused, &self.current) else {
            return;
        };
        let spinner = GLYPHS.spinner.get(self.frame).copied().unwrap_or('-');
        let waited = live::wait(current.began.elapsed());
        let mut line = format!("{spinner} {}   {waited}", current.stage.doing);
        if let Some(detail) = &current.detail {
            line.push_str("   ");
            line.push_str(detail);
        }
        let line: String = line.chars().take(self.width.saturating_sub(1)).collect();
        let count = line.chars().count();
        let _ = write!(self.out, "\r{line}{}", " ".repeat(self.drawn.saturating_sub(count)));
        let _ = self.out.flush();
        self.drawn = count;
    }
}

/// The log a command writes its steps and its commands' output to.
pub struct Log {
    path: PathBuf,
    file: File,
}

impl Log {
    /// A new log in `dir`, for `command`, such as `install`, named by the UTC time it began.
    /// The log and its directory are yours alone: 0600 in 0700 on Unix, where a directory made
    /// wider before loses the rest; on Windows, `%LOCALAPPDATA%` is yours already.
    pub fn create(dir: &Path, command: &str) -> Result<Self, String> {
        let mut making = std::fs::DirBuilder::new();
        making.recursive(true);
        let mut opening = File::options();
        opening.create_new(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
            making.mode(0o700);
            opening.mode(0o600);
        }
        making.create(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(dir)
                .map_err(|e| format!("{}: {e}", dir.display()))?
                .permissions()
                .mode();
            if mode & 0o077 != 0 {
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode & 0o700))
                    .map_err(|e| format!("{}: {e}", dir.display()))?;
            }
        }
        let time = Timestamp::now().strftime("%Y%m%dT%H%M%SZ");
        // Another run of the command in the same second takes the next free name.
        for run in 0..100 {
            let name = if run == 0 {
                format!("{command}-{time}.log")
            } else {
                format!("{command}-{time}-{run}.log")
            };
            let path = std::path::absolute(dir.join(name)).map_err(|e| format!("{}: {e}", dir.display()))?;
            match opening.open(&path) {
                Ok(file) => return Ok(Self { path, file }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        Err(format!("{}: 100 logs of {command} began at {time}", dir.display()))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn line(&mut self, line: &str) {
        let _ = writeln!(self.file, "{line}");
    }

    /// The log's last `TAIL` lines.
    pub fn tail(&self) -> Vec<String> {
        let text = std::fs::read(&self.path).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        let mut tail = VecDeque::with_capacity(TAIL);
        for line in text.lines() {
            if tail.len() == TAIL {
                tail.pop_front();
            }
            tail.push_back(line.to_owned());
        }
        tail.into()
    }

    /// A handle on the log file, for a command's output.
    pub fn handle(&self) -> Option<File> {
        self.file.try_clone().ok()
    }
}

/// Where l8s's logs go: `XDG_STATE_HOME`'s, or `~/.local/state`'s, `l8s/logs` on Linux and macOS;
/// `%LOCALAPPDATA%\l8s\logs` on Windows.
pub fn log_dir() -> Result<PathBuf, String> {
    use etcetera::BaseStrategy as _;
    if !cfg!(windows)
        && let Some(state) = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
    {
        return Ok(state.join("l8s").join("logs"));
    }
    let base = etcetera::choose_base_strategy().map_err(|e| e.to_string())?;
    let dir = if cfg!(windows) {
        base.cache_dir()
    } else {
        base.state_dir()
            .unwrap_or_else(|| base.home_dir().join(".local").join("state"))
    };
    Ok(dir.join("l8s").join("logs"))
}

/// The console of this l8s process.
struct Console {
    verbose: bool,
    command: String,
    log: Option<Log>,
    /// Why l8s couldn't open its log, which it says once, then shows the steps on the terminal.
    no_log: bool,
    stages: Option<Stages<std::io::Stderr>>,
}

static CONSOLE: Mutex<Console> = Mutex::new(Console {
    verbose: false,
    command: String::new(),
    log: None,
    no_log: false,
    stages: None,
});

/// Sets up the console for `command`, such as `install` or `models-add`, with `verbose`.
pub fn set_up(verbose: bool, command: &str) {
    let mut console = lock(&CONSOLE);
    console.verbose = verbose;
    command.clone_into(&mut console.command);
}

impl Console {
    /// The log, opened on the first line it takes.
    fn log(&mut self) -> Option<&mut Log> {
        if self.log.is_none() && !self.no_log {
            let command = if self.command.is_empty() { "l8s" } else { &self.command };
            match log_dir().and_then(|dir| Log::create(&dir, command)) {
                Ok(log) => self.log = Some(log),
                Err(e) => {
                    self.no_log = true;
                    self.verbose = true;
                    eprintln!("l8s: can't write a log, so the steps show here: {e}");
                }
            }
        }
        self.log.as_mut()
    }

    /// Whether a stage line shows on the terminal, so the steps and the commands' output go to
    /// the log alone.
    fn staged(&self) -> bool {
        !self.verbose && self.stages.as_ref().is_some_and(Stages::under_way)
    }
}

/// Whether a stage line shows on the terminal, so the steps and the commands' output go to the
/// log alone.
pub fn staged() -> bool {
    lock(&CONSOLE).staged()
}

/// Writes `line`, a step or a command's output, to the log, and to the terminal too with
/// `--verbose`, or while no stage line shows, as for a plan that names no stages.
pub fn detail(line: &str) {
    let mut console = lock(&CONSOLE);
    if let Some(log) = console.log() {
        log.line(line);
    }
    if !console.staged() {
        eprintln!("{line}");
    }
}

/// Writes `line` to the log alone, as what l8s shows another way, such as a wait's reason.
pub fn log_only(line: &str) {
    if let Some(log) = lock(&CONSOLE).log() {
        log.line(line);
    }
}

/// Points this process's console at `log`, as a test's own.
#[cfg(test)]
pub fn log_to(log: Option<Log>, verbose: bool) {
    let mut console = lock(&CONSOLE);
    console.log = log;
    console.verbose = verbose;
    console.stages = None;
}

/// Prints `short` on the terminal, or `full` with `--verbose`, and writes `full` to the log.
pub fn brief(short: &str, full: &str) {
    let mut console = lock(&CONSOLE);
    if let Some(log) = console.log() {
        log.line(full);
    }
    eprintln!("{}", if console.verbose { full } else { short });
}

/// A handle on the log, for a command's output while a stage line shows.
pub fn log_handle() -> Option<File> {
    let mut console = lock(&CONSOLE);
    console.log().and_then(|log| log.handle())
}

/// Begins `stage`, ending the one under way with its check mark; with `--verbose`, the log alone
/// says so.
pub fn begin(stage: Stage) {
    let mut console = lock(&CONSOLE);
    let doing = stage.doing.clone();
    if let Some(log) = console.log() {
        log.line(&format!("l8s: {} {doing}", now_utc()));
    }
    if console.verbose {
        return;
    }
    if console.stages.is_none() {
        let terminal = std::io::stderr().is_terminal() && std::env::var_os("TERM").is_none_or(|term| term != "dumb");
        console.stages = Some(Stages::new(std::io::stderr(), terminal));
        if terminal {
            std::thread::spawn(|| {
                loop {
                    std::thread::sleep(TICK);
                    if let Some(stages) = &mut lock(&CONSOLE).stages {
                        stages.tick();
                    }
                }
            });
        }
    }
    if let Some(stages) = &mut console.stages {
        stages.begin(stage);
    }
}

/// Says how far along the stage under way is, such as a download's bytes.
pub fn progress(detail: &str) {
    if let Some(stages) = &mut lock(&CONSOLE).stages {
        stages.detail(detail);
    }
}

/// Says what the stage under way found, which its check mark's line shows.
pub fn summary(text: &str) {
    if let Some(stages) = &mut lock(&CONSOLE).stages {
        stages.summary(text);
    }
}

/// Prints `line`, which stays, above the stage line, and writes it to the log.
pub fn note(line: &str) {
    let mut console = lock(&CONSOLE);
    if let Some(log) = console.log.as_mut() {
        log.line(line);
    }
    match &mut console.stages {
        Some(stages) if stages.under_way() => stages.note(line),
        _ => eprintln!("{line}"),
    }
}

/// Clears the stage line while `f` runs, such as sudo asking for a password, then draws it again.
pub fn paused<T>(f: impl FnOnce() -> T) -> T {
    if let Some(stages) = &mut lock(&CONSOLE).stages {
        stages.pause();
    }
    let done = f();
    if let Some(stages) = &mut lock(&CONSOLE).stages {
        stages.resume();
    }
    done
}

/// Ends the stage under way with its check mark.
pub fn finish() {
    if let Some(stages) = &mut lock(&CONSOLE).stages {
        stages.finish();
    }
}

/// Ends the stage under way with a cross, and gives what to show before the error: the log's
/// last lines and its path, if the steps went to the log alone, else its path.
pub fn failed() -> Option<String> {
    let mut console = lock(&CONSOLE);
    let shown = console.stages.as_ref().is_some_and(Stages::under_way);
    if let Some(stages) = &mut console.stages {
        stages.fail();
    }
    let log = console.log.as_ref()?;
    // The terminal showed the steps as they ran, or no stage hid them, so the path alone is news.
    Some(if shown && !console.verbose {
        failure(log)
    } else {
        format!("l8s: the whole log: {}", log.path().display())
    })
}

/// The last lines of `log`, and where it is.
fn failure(log: &Log) -> String {
    let mut said = String::from("l8s: the log's last lines:\n");
    for line in log.tail() {
        said.push_str("  ");
        said.push_str(&line);
        said.push('\n');
    }
    let _ = write!(said, "l8s: the whole log: {}", log.path().display());
    said
}

fn now_utc() -> String {
    Timestamp::now().strftime("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(stages: Stages<Vec<u8>>) -> String {
        String::from_utf8(stages.out).unwrap()
    }

    #[test]
    fn off_a_terminal_each_stage_says_when_it_begins_and_ends_with_no_carriage_return() {
        let mut stages = Stages::new(Vec::new(), false);
        stages.begin(Stage::new("Installing K3s v1.37.2", "Installed K3s v1.37.2"));
        stages.detail("waiting for K3s's install script");
        stages.tick();
        stages.begin(Stage::new("Installing Lemonnetes", "Installed Lemonnetes"));
        stages.summary("2.3 GiB to download at most");
        stages.finish();
        let said = text(stages);
        assert!(!said.contains('\r'), "{said:?}");
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines.len(), 4, "{said}");
        assert_eq!(lines[0], "  Installing K3s v1.37.2");
        assert!(
            lines[1].starts_with(&format!("{} Installed K3s v1.37.2   ", GLYPHS.done)),
            "{said}"
        );
        assert_eq!(lines[2], "  Installing Lemonnetes");
        assert!(
            lines[3].starts_with(&format!(
                "{} Installed Lemonnetes (2.3 GiB to download at most)   ",
                GLYPHS.done
            )),
            "{said}"
        );
    }

    #[test]
    fn on_a_terminal_one_line_spins_with_its_progress_and_ends_in_a_check_mark() {
        let mut stages = Stages::new(Vec::new(), true);
        stages.width = 200;
        stages.begin(Stage::new("Installing Lemonnetes", "Installed Lemonnetes"));
        stages.detail("downloading Qwen3-4B, 1.4 GiB of 2.3 GiB (60%) at 41.0 MiB/s");
        stages.tick();
        stages.note("l8s: deleting Tool code-runner");
        stages.finish();
        let said = text(stages);
        // Every redraw starts at the line's beginning, and the line ends only with the stage.
        let drawn: Vec<&str> = said.split('\r').collect();
        assert!(
            drawn.iter().any(
                |d| d.starts_with(&format!("{} Installing Lemonnetes   ", GLYPHS.spinner[1]))
                    && d.ends_with("downloading Qwen3-4B, 1.4 GiB of 2.3 GiB (60%) at 41.0 MiB/s")
            ),
            "{said:?}"
        );
        assert!(said.contains("\rl8s: deleting Tool code-runner\n"), "{said:?}");
        let last = said.rsplit('\r').next().unwrap();
        assert!(
            last.starts_with(&format!("{} Installed Lemonnetes   ", GLYPHS.done)),
            "{said:?}"
        );
        assert!(last.ends_with('\n') && last.matches('\n').count() == 1, "{said:?}");
    }

    #[test]
    fn a_stage_line_is_cut_to_the_terminal_s_width() {
        let mut stages = Stages::new(Vec::new(), true);
        stages.width = 30;
        stages.begin(Stage::new("Installing Lemonnetes", "Installed Lemonnetes"));
        stages.detail("downloading Qwen3-4B, 1.4 GiB of 2.3 GiB (60%) at 41.0 MiB/s");
        let said = text(stages);
        assert!(said.split('\r').all(|line| line.chars().count() <= 29), "{said:?}");
    }

    #[test]
    fn a_failed_stage_ends_in_a_cross_with_what_it_was_doing() {
        let mut stages = Stages::new(Vec::new(), false);
        stages.begin(Stage::new("Starting the engines", "Engines ready"));
        stages.fail();
        let said = text(stages);
        assert!(
            said.ends_with(&format!("{} Starting the engines   0s\n", GLYPHS.failed)),
            "{said:?}"
        );
    }

    #[test]
    fn a_paused_line_is_cleared_and_drawn_again_after() {
        let mut stages = Stages::new(Vec::new(), true);
        stages.begin(Stage::new("Installing K3s", "Installed K3s"));
        let before = stages.out.len();
        stages.pause();
        stages.tick();
        let cleared = String::from_utf8(stages.out[before..].to_vec()).unwrap();
        assert!(cleared.trim_matches(['\r', ' ']).is_empty(), "{cleared:?}");
        stages.resume();
        assert!(text(stages).ends_with(&format!("{} Installing K3s   0s", GLYPHS.spinner[1])));
    }

    #[cfg(unix)]
    #[test]
    fn with_verbose_the_log_keeps_a_command_s_output_and_a_wait_s_reasons_too() {
        let dir = std::env::temp_dir().join(format!("l8s-console-verbose-{}", std::process::id()));
        let log = Log::create(&dir, "test").unwrap();
        let path = log.path().to_path_buf();
        log_to(Some(log), true);
        let ran = crate::plan::Run::new(["sh", "-c", "echo to-stdout; echo to-stderr >&2"]).run(None);
        let waiting = crate::progress::Waiting::start("waiting for the test");
        waiting.update("the test still runs");
        waiting.done("the test ended");
        // A command with a log of its own, as rdctl start has.
        let mut own = crate::plan::Run::new(["sh", "-c", "echo in-its-own-log; exit 3"]);
        own.log = Some(dir.join("own.log"));
        let own = own.run(None);
        // With --verbose, a failure still says where the log is, though its lines showed as they ran.
        let reported = failed();
        // Off --verbose, a stage line shows, and a wait's reasons each reach the log, however soon
        // one follows another.
        lock(&CONSOLE).verbose = false;
        begin(Stage::new("Testing", "Tested"));
        let staged = crate::progress::Waiting::start("waiting for the staged test");
        staged.update("a first reason");
        staged.update("a second reason, at once");
        finish();
        log_to(None, false);
        let logged = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        ran.unwrap();
        assert!(own.is_err());
        for said in [
            "to-stdout",
            "to-stderr",
            "waiting for the test: the test still runs",
            "the test ended, after ",
            "in-its-own-log",
            "waiting for the staged test: a first reason",
            "waiting for the staged test: a second reason, at once",
        ] {
            assert!(logged.contains(said), "{said} not in {logged}");
        }
        assert_eq!(reported, Some(format!("l8s: the whole log: {}", path.display())));
    }

    #[test]
    fn two_runs_of_a_command_in_one_second_each_get_a_log() {
        let dir = std::env::temp_dir().join(format!("l8s-console-twice-{}", std::process::id()));
        let logs: Vec<Log> = (0..3).map(|_| Log::create(&dir, "install").unwrap()).collect();
        let paths: std::collections::BTreeSet<_> = logs.iter().map(Log::path).collect();
        let count = paths.len();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(count, 3);
    }

    #[cfg(unix)]
    #[test]
    fn a_log_is_its_user_s_alone() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!("l8s-console-mode-{}", std::process::id()));
        let logs = dir.join("l8s").join("logs");
        // A directory an earlier l8s made, open to others.
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::set_permissions(&logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let log = Log::create(&logs, "install").unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let (file, folder) = (mode(log.path()), mode(&logs));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!((file, folder), (0o600, 0o700), "{file:o} {folder:o}");
    }

    #[test]
    fn a_note_ci_looks_for_prints_whole_off_a_terminal_and_on_one() {
        let note = "l8s: deleting Tool code-runner, whose approvedFor changes from [finance] to [], which a Tool never does in place; the upgrade creates it again";
        for terminal in [false, true] {
            let mut stages = Stages::new(Vec::new(), terminal);
            stages.width = 40;
            stages.begin(Stage::new("Upgrading Lemonnetes", "Upgraded Lemonnetes"));
            stages.note(note);
            stages.finish();
            let said = text(stages);
            // What a terminal shows of each line: the text after its last carriage return.
            assert!(
                said.lines().any(|line| line.rsplit('\r').next() == Some(note)),
                "{said:?}"
            );
        }
    }

    #[test]
    fn a_log_keeps_every_line_and_a_failure_shows_its_last_twenty_and_its_path() {
        let dir = std::env::temp_dir().join(format!("l8s-console-{}", std::process::id()));
        let mut log = Log::create(&dir, "install").unwrap();
        let name = log.path().file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("install-") && name.ends_with("Z.log"), "{name}");
        for n in 1..=25 {
            log.line(&format!("l8s: [kube] step {n}"));
        }
        let written = std::fs::read_to_string(log.path()).unwrap();
        let said = failure(&log);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(written.lines().count(), 25);
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines.len(), 22, "{said}");
        assert_eq!(lines[1], "  l8s: [kube] step 6");
        assert_eq!(lines[20], "  l8s: [kube] step 25");
        assert!(
            lines[21].starts_with("l8s: the whole log: ") && Path::new(&lines[21][20..]).is_absolute(),
            "{said}"
        );
    }
}
