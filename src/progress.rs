use std::{
    borrow::Cow,
    fmt::Write as _,
    io::{IsTerminal, Write},
    ops::Range,
    path::Path,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

use crate::{
    output::{self, Status, Style},
    plan::{Job, Plan},
};

const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const STATUS_WIDTH: usize = 12;
const TICK_INTERVAL: Duration = Duration::from_millis(80);
const PROGRESS_REDRAW_INTERVAL: Duration = Duration::from_millis(30);

/// Parsed live progress event from Cargo's stderr output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildUpdate {
    Ratio {
        verb: String,
        done: usize,
        total: usize,
        active: Option<String>,
    },
    Percent {
        verb: String,
        percent: u8,
    },
    Activity(String),
    Compiling(String),
    Finished,
}

/// Remove ANSI CSI, OSC, and simple escape sequences from a string.
pub fn strip_ansi(text: &str) -> Cow<'_, str> {
    if !text.contains('\x1b') {
        return Cow::Borrowed(text);
    }
    let bytes = text.as_bytes();
    let mut output = String::with_capacity(text.len());
    let mut index = 0;
    let mut clean_start = 0;
    while index < bytes.len() {
        if bytes[index] != 0x1b {
            index += 1;
            continue;
        }
        output.push_str(&text[clean_start..index]);
        index += 1;
        if index >= bytes.len() {
            clean_start = index;
            break;
        }
        match bytes[index] {
            b'[' => {
                index += 1;
                while index < bytes.len() {
                    let byte = bytes[index];
                    index += 1;
                    if (0x40..=0x7e).contains(&byte) {
                        break;
                    }
                }
            }
            b']' => {
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == 0x07 {
                        index += 1;
                        break;
                    }
                    if bytes[index] == 0x1b
                        && index + 1 < bytes.len()
                        && bytes[index + 1] == b'\\'
                    {
                        index += 2;
                        break;
                    }
                    index += 1;
                }
            }
            _ => {
                index += 1;
            }
        }
        clean_start = index;
    }
    if clean_start < text.len() {
        output.push_str(&text[clean_start..]);
    }
    Cow::Owned(output)
}

/// Returns true when a carriage-return stderr line is an ephemeral Cargo
/// progress bar that should not pollute retained failure diagnostics.
pub fn is_transient_progress(line: &str) -> bool {
    let stripped = strip_ansi(line);
    parse_progress_bar(stripped.trim()).is_some()
}

/// Parse a Cargo stderr line (newline- or carriage-return-delimited) into a
/// structured progress update when recognized.
pub fn parse_cargo_stderr(line: &str) -> Option<BuildUpdate> {
    let stripped = strip_ansi(line);
    let trimmed = stripped.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(bar) = parse_progress_bar(trimmed) {
        return Some(bar);
    }
    if let Some(rest) = trimmed.strip_prefix("Compiling ") {
        let name = rest.split_whitespace().next()?;
        return Some(BuildUpdate::Compiling(name.to_owned()));
    }
    if trimmed.starts_with("Finished ") {
        return Some(BuildUpdate::Finished);
    }
    if let Some(rest) = trimmed.strip_prefix("Updating ") {
        return Some(BuildUpdate::Activity(format!("updating {rest}")));
    }
    if trimmed.starts_with("Locking ") {
        return Some(BuildUpdate::Activity("locking dependencies".into()));
    }
    if trimmed.starts_with("Downloading ") {
        return Some(BuildUpdate::Activity("downloading crates".into()));
    }
    if let Some(rest) = trimmed.strip_prefix("Downloaded ") {
        let name = rest.split_whitespace().next()?;
        return Some(BuildUpdate::Activity(format!("downloaded {name}")));
    }
    if let Some(rest) = trimmed.strip_prefix("Fetching ") {
        return Some(BuildUpdate::Activity(format!("fetching {rest}")));
    }
    if trimmed.starts_with("Blocking ") {
        return Some(BuildUpdate::Activity("waiting for cargo lock".into()));
    }
    None
}

fn parse_progress_bar(trimmed: &str) -> Option<BuildUpdate> {
    let (verb, after_open) = trimmed.split_once(" [")?;
    if verb.is_empty() || !verb.bytes().all(|byte| byte.is_ascii_alphabetic()) {
        return None;
    }
    let (bar, after_close) = after_open.split_once(']')?;
    if bar.is_empty() || !bar.chars().all(is_bar_glyph) {
        return None;
    }
    let rest = after_close.trim();
    let (metric, active) = match rest.split_once(':') {
        Some((metric, active)) => (metric.trim(), Some(active.trim())),
        None => (rest, None),
    };
    if let Some((done, total)) = metric.split_once('/') {
        let done: usize = done.trim().parse().ok()?;
        let total: usize = total.trim().parse().ok()?;
        if total == 0 {
            return None;
        }
        return Some(BuildUpdate::Ratio {
            verb: verb.to_owned(),
            done: done.min(total),
            total,
            active: active.filter(|text| !text.is_empty()).map(str::to_owned),
        });
    }
    let token = metric.split_whitespace().next()?;
    let pct = token.strip_suffix('%')?;
    let whole = pct.split('.').next()?;
    let percent: u8 = whole.parse().ok()?;
    Some(BuildUpdate::Percent {
        verb: verb.to_owned(),
        percent: percent.min(100),
    })
}

const fn is_bar_glyph(character: char) -> bool {
    matches!(
        character,
        ' ' | '='
            | '>'
            | '#'
            | '-'
            | '─'
            | '━'
            | '█'
            | '▉'
            | '▊'
            | '▋'
            | '▌'
            | '▍'
            | '▎'
            | '▏'
            | '░'
            | '▒'
            | '▓'
    )
}

/// Deferred diagnostics collected while the live TTY display is active so they
/// print cleanly after the final progress frame.
#[derive(Default)]
pub struct DeferredOutput {
    warnings: Vec<String>,
    failures: Vec<(String, String)>,
}

impl DeferredOutput {
    const fn is_empty(&self) -> bool {
        self.warnings.is_empty() && self.failures.is_empty()
    }
}

pub struct Reporter {
    mode: Mode,
}

enum Mode {
    Plain,
    Live(Style),
}

impl Reporter {
    pub fn detect(plan: &Plan, verbose: bool) -> Self {
        let style = Style::detect(std::io::stdout().is_terminal());
        let (_, height) = output::terminal_size();
        let targets: usize =
            plan.jobs.iter().map(|job| job.destinations.len()).sum();
        let fits = height.is_none_or(|rows| targets + 2 <= rows);
        let mode = if !verbose
            && style.supports_interactive()
            && targets > 0
            && fits
        {
            Mode::Live(style)
        } else {
            Mode::Plain
        };
        Self { mode }
    }

    pub fn run<T>(
        &self,
        plan: &Plan,
        work: impl FnOnce(&DeployProgress) -> T,
    ) -> (T, DeferredOutput) {
        let Mode::Live(style) = &self.mode else {
            let progress = DeployProgress::plain();
            return (work(&progress), DeferredOutput::default());
        };
        let started = Instant::now();
        let (rows, job_ranges) = build_rows(plan, started);
        let (sender, receiver) = mpsc::channel();
        println!();
        thread::scope(|scope| {
            let renderer = scope.spawn(move || {
                render_loop(&receiver, rows, &job_ranges, style)
            });
            let progress = DeployProgress::live(sender.clone());
            let result = work(&progress);
            drop(progress);
            let _ = sender.send(Event::Finish);
            drop(sender);
            let deferred = renderer.join().unwrap_or_default();
            (result, deferred)
        })
    }

    pub fn print_deferred(&self, deferred: &DeferredOutput) {
        if !matches!(self.mode, Mode::Live(_)) {
            return;
        }
        if !deferred.is_empty() {
            println!();
            for warning in &deferred.warnings {
                output::warning(warning);
            }
            for (name, error) in &deferred.failures {
                output::status(Status::Fail, name, error.trim_end());
            }
        }
        println!();
    }
}

fn build_rows(
    plan: &Plan,
    started: Instant,
) -> (Vec<TargetRow>, Vec<Range<usize>>) {
    let mut rows = Vec::new();
    let mut ranges = Vec::with_capacity(plan.jobs.len());
    for job in &plan.jobs {
        let start = rows.len();
        for destination in &job.destinations {
            let waiting_on =
                (destination.name != job.name).then(|| job.name.clone());
            rows.push(TargetRow {
                name: destination.name.clone(),
                builder: job.name.clone(),
                started,
                phase: Phase::Waiting(waiting_on),
            });
        }
        ranges.push(start..rows.len());
    }
    (rows, ranges)
}

pub struct DeployProgress {
    sender: Option<Sender<Event>>,
}

impl DeployProgress {
    const fn plain() -> Self {
        Self { sender: None }
    }

    const fn live(sender: Sender<Event>) -> Self {
        Self {
            sender: Some(sender),
        }
    }

    pub fn job(&self, job_index: usize, job: &Job) -> JobProgress {
        self.sender.as_ref().map_or_else(
            || JobProgress {
                inner: JobProgressInner::Plain {
                    builder: job.name.clone(),
                    location: job.location.to_string(),
                    destinations: job
                        .destinations
                        .iter()
                        .map(|destination| destination.name.clone())
                        .collect(),
                },
            },
            |sender| JobProgress {
                inner: JobProgressInner::Live {
                    job_index,
                    builder: job.name.clone(),
                    sender: sender.clone(),
                },
            },
        )
    }

    pub fn worker_panicked(&self, job_index: usize, job: &Job) {
        if let Some(sender) = &self.sender {
            let _ = sender.send(Event::BuildFailed {
                job_index,
                builder: job.name.clone(),
                error: "worker panicked".into(),
            });
        } else {
            output::status(Status::Fail, &job.name, "worker panicked");
        }
    }
}

#[derive(Clone)]
pub struct JobProgress {
    inner: JobProgressInner,
}

#[derive(Clone)]
enum JobProgressInner {
    Plain {
        builder: String,
        location: String,
        destinations: Vec<String>,
    },
    Live {
        job_index: usize,
        builder: String,
        sender: Sender<Event>,
    },
}

impl JobProgress {
    pub const fn wants_cargo_progress(&self) -> bool {
        matches!(self.inner, JobProgressInner::Live { .. })
    }

    pub fn started(&self) {
        if let JobProgressInner::Plain {
            builder,
            location,
            destinations,
        } = &self.inner
        {
            output::status(
                Status::Build,
                builder,
                &format!("{location}: starting"),
            );
            for destination in destinations {
                output::status(Status::Wait, destination, builder);
            }
        }
    }

    fn set_job_phase(&self, phase: Phase) {
        if let JobProgressInner::Live {
            job_index, sender, ..
        } = &self.inner
        {
            let _ = sender.send(Event::JobPhase {
                job_index: *job_index,
                phase,
            });
        }
    }

    pub fn connecting(&self, host: &str) {
        self.set_job_phase(Phase::Connecting {
            host: host.to_owned(),
        });
    }

    pub fn locking_local(&self) {
        self.set_job_phase(Phase::LockingLocal);
    }

    pub fn syncing(&self, host: &str) {
        self.set_job_phase(Phase::Syncing {
            host: host.to_owned(),
        });
    }

    pub fn building(&self) {
        self.set_job_phase(Phase::Building(CompileProgress::Starting));
    }

    pub fn cargo_stderr(&self, line: &str) {
        if let JobProgressInner::Live {
            job_index, sender, ..
        } = &self.inner
            && let Some(update) = parse_cargo_stderr(line)
        {
            let _ = sender.send(Event::JobBuildUpdate {
                job_index: *job_index,
                update,
            });
        }
    }

    pub fn artifact_compiled(&self, target: &str) {
        if let JobProgressInner::Live {
            job_index, sender, ..
        } = &self.inner
        {
            let _ = sender.send(Event::JobArtifactCompiled {
                job_index: *job_index,
                target: target.to_owned(),
            });
        }
    }

    pub fn retrieving(
        &self,
        binary: &str,
        index: usize,
        total: usize,
        host: &str,
    ) {
        self.set_job_phase(Phase::Retrieving {
            binary: binary.to_owned(),
            index,
            total,
            host: host.to_owned(),
        });
    }

    pub fn staging(&self, binary: &str, index: usize, total: usize) {
        self.set_job_phase(Phase::Staging {
            binary: binary.to_owned(),
            index,
            total,
        });
    }

    pub fn built(&self, elapsed: Duration, install_fan_out: usize) {
        match &self.inner {
            JobProgressInner::Plain { builder, .. } => {
                output::status(
                    Status::Built,
                    builder,
                    &format!("finished in {:.1}s", elapsed.as_secs_f64()),
                );
            }
            JobProgressInner::Live {
                job_index, sender, ..
            } => {
                let _ = sender.send(Event::JobBuilt {
                    job_index: *job_index,
                    queued_from: install_fan_out,
                });
            }
        }
    }

    pub fn build_failed(&self, error: &anyhow::Error) {
        match &self.inner {
            JobProgressInner::Plain {
                builder,
                destinations,
                ..
            } => {
                output::status(Status::Fail, builder, &format!("{error:#}"));
                for destination in destinations {
                    output::status(Status::Skip, destination, "builder failed");
                }
            }
            JobProgressInner::Live {
                job_index,
                builder,
                sender,
            } => {
                let _ = sender.send(Event::BuildFailed {
                    job_index: *job_index,
                    builder: builder.clone(),
                    error: format!("{error:#}"),
                });
            }
        }
    }

    pub fn installing(
        &self,
        dest_index: usize,
        path: &Path,
        index: usize,
        total: usize,
    ) {
        if let JobProgressInner::Live {
            job_index, sender, ..
        } = &self.inner
        {
            let _ = sender.send(Event::DestInstalling {
                job_index: *job_index,
                dest_index,
                path: path.display().to_string(),
                index,
                total,
            });
        }
    }

    pub fn installed_binary(&self, dest_name: &str, path: &Path) {
        if matches!(self.inner, JobProgressInner::Plain { .. }) {
            output::status(Status::Ok, dest_name, &path.display().to_string());
        }
    }

    pub fn deployed(
        &self,
        dest_index: usize,
        directory: &Path,
        binaries: &[String],
    ) {
        if let JobProgressInner::Live {
            job_index, sender, ..
        } = &self.inner
        {
            let detail = format_deployed_detail(directory, binaries);
            let _ = sender.send(Event::DestDeployed {
                job_index: *job_index,
                dest_index,
                detail,
            });
        }
    }

    pub fn install_failed(
        &self,
        dest_index: usize,
        dest_name: &str,
        error: &anyhow::Error,
    ) {
        match &self.inner {
            JobProgressInner::Plain { .. } => {
                output::status(Status::Fail, dest_name, &format!("{error:#}"));
            }
            JobProgressInner::Live {
                job_index, sender, ..
            } => {
                let _ = sender.send(Event::DestFailed {
                    job_index: *job_index,
                    dest_index,
                    name: dest_name.to_owned(),
                    error: format!("{error:#}"),
                });
            }
        }
    }

    pub fn warning(&self, message: String) {
        match &self.inner {
            JobProgressInner::Plain { .. } => output::warning(&message),
            JobProgressInner::Live { sender, .. } => {
                let _ = sender.send(Event::Warning(message));
            }
        }
    }
}

fn format_deployed_detail(directory: &Path, binaries: &[String]) -> String {
    match binaries {
        [single] => directory.join(single).display().to_string(),
        many => format!("{}/{{{}}}", directory.display(), many.join(", ")),
    }
}

enum Event {
    JobPhase {
        job_index: usize,
        phase: Phase,
    },
    JobBuildUpdate {
        job_index: usize,
        update: BuildUpdate,
    },
    JobArtifactCompiled {
        job_index: usize,
        target: String,
    },
    JobBuilt {
        job_index: usize,
        queued_from: usize,
    },
    BuildFailed {
        job_index: usize,
        builder: String,
        error: String,
    },
    DestInstalling {
        job_index: usize,
        dest_index: usize,
        path: String,
        index: usize,
        total: usize,
    },
    DestDeployed {
        job_index: usize,
        dest_index: usize,
        detail: String,
    },
    DestFailed {
        job_index: usize,
        dest_index: usize,
        name: String,
        error: String,
    },
    Warning(String),
    Finish,
}

impl Event {
    const fn is_phase_transition(&self) -> bool {
        !matches!(
            self,
            Self::JobBuildUpdate { .. }
                | Self::JobArtifactCompiled { .. }
                | Self::Warning(_)
        )
    }
}

#[derive(Clone)]
enum CompileProgress {
    Starting,
    Activity(String),
    Artifacts {
        count: usize,
        last: String,
    },
    Percent {
        verb: String,
        percent: u8,
    },
    Ratio {
        verb: String,
        done: usize,
        total: usize,
        active: Option<String>,
    },
}

impl CompileProgress {
    fn apply(&mut self, update: BuildUpdate) {
        match update {
            BuildUpdate::Ratio {
                verb,
                done,
                total,
                active,
            } => {
                *self = Self::Ratio {
                    verb,
                    done,
                    total,
                    active,
                };
            }
            BuildUpdate::Percent { verb, percent } => {
                if !matches!(self, Self::Ratio { .. }) {
                    *self = Self::Percent { verb, percent };
                }
            }
            BuildUpdate::Activity(text) => {
                if !matches!(self, Self::Ratio { .. }) {
                    *self = Self::Activity(text);
                }
            }
            BuildUpdate::Compiling(crate_name) => {
                let building_ratio = matches!(
                    self,
                    Self::Ratio { verb, .. } if verb == "Building" || verb == "Checking"
                );
                if !building_ratio {
                    *self = Self::Activity(format!("compiling {crate_name}"));
                }
            }
            BuildUpdate::Finished => {
                if let Self::Ratio {
                    done,
                    total,
                    active,
                    ..
                } = self
                {
                    *done = *total;
                    *active = None;
                }
            }
        }
    }

    fn apply_artifact(&mut self, target: &str) {
        match self {
            Self::Ratio { .. } => {}
            Self::Artifacts { count, last } => {
                *count += 1;
                target.clone_into(last);
            }
            _ => {
                *self = Self::Artifacts {
                    count: 1,
                    last: target.to_owned(),
                };
            }
        }
    }
}

#[derive(Clone)]
enum Phase {
    Waiting(Option<String>),
    Connecting {
        host: String,
    },
    LockingLocal,
    Syncing {
        host: String,
    },
    Building(CompileProgress),
    Retrieving {
        binary: String,
        index: usize,
        total: usize,
        host: String,
    },
    Staging {
        binary: String,
        index: usize,
        total: usize,
    },
    QueuedInstall,
    Installing {
        path: String,
        index: usize,
        total: usize,
    },
    Deployed {
        detail: String,
        elapsed: Duration,
    },
    Skipped {
        reason: String,
        elapsed: Duration,
    },
    Failed {
        reason: String,
        elapsed: Duration,
    },
}

impl Phase {
    const fn is_active(&self) -> bool {
        !matches!(
            self,
            Self::Deployed { .. } | Self::Skipped { .. } | Self::Failed { .. }
        )
    }
}

struct TargetRow {
    name: String,
    builder: String,
    started: Instant,
    phase: Phase,
}

impl TargetRow {
    fn elapsed(&self, now: Instant) -> Duration {
        match &self.phase {
            Phase::Deployed { elapsed, .. }
            | Phase::Skipped { elapsed, .. }
            | Phase::Failed { elapsed, .. } => *elapsed,
            _ => now.saturating_duration_since(self.started),
        }
    }
}

fn render_loop(
    receiver: &mpsc::Receiver<Event>,
    mut rows: Vec<TargetRow>,
    job_ranges: &[Range<usize>],
    style: &Style,
) -> DeferredOutput {
    let mut deferred = DeferredOutput::default();
    let mut rendered_lines = 0;
    let mut last_body = String::new();
    let mut tick: usize = 0;
    let mut last_render = Instant::now();
    let mut dirty = false;

    write_frame(
        &rows,
        style,
        tick,
        &mut rendered_lines,
        &mut last_body,
        Instant::now(),
    );

    loop {
        let timeout = if dirty {
            PROGRESS_REDRAW_INTERVAL.saturating_sub(last_render.elapsed())
        } else {
            TICK_INTERVAL
        };
        let mut finished = false;
        let mut urgent = false;
        match receiver.recv_timeout(timeout) {
            Ok(event) => {
                urgent |= event.is_phase_transition();
                if apply_event(
                    event,
                    &mut rows,
                    job_ranges,
                    &mut deferred,
                    Instant::now(),
                ) {
                    finished = true;
                } else {
                    dirty = true;
                }
                while let Ok(next) = receiver.try_recv() {
                    urgent |= next.is_phase_transition();
                    if apply_event(
                        next,
                        &mut rows,
                        job_ranges,
                        &mut deferred,
                        Instant::now(),
                    ) {
                        finished = true;
                    } else {
                        dirty = true;
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if rows.iter().any(|row| row.phase.is_active()) {
                    tick = tick.wrapping_add(1);
                    dirty = true;
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                finished = true;
            }
        }

        if finished {
            write_frame(
                &rows,
                style,
                tick,
                &mut rendered_lines,
                &mut last_body,
                Instant::now(),
            );
            break;
        }

        if dirty
            && (urgent || last_render.elapsed() >= PROGRESS_REDRAW_INTERVAL)
        {
            if last_render.elapsed() >= TICK_INTERVAL
                && rows.iter().any(|row| row.phase.is_active())
            {
                tick = tick.wrapping_add(1);
            }
            let now = Instant::now();
            write_frame(
                &rows,
                style,
                tick,
                &mut rendered_lines,
                &mut last_body,
                now,
            );
            last_render = now;
            dirty = false;
        }
    }

    deferred
}

fn apply_event(
    event: Event,
    rows: &mut [TargetRow],
    job_ranges: &[Range<usize>],
    deferred: &mut DeferredOutput,
    now: Instant,
) -> bool {
    match event {
        Event::JobPhase { job_index, phase } => {
            for row in job_rows(rows, job_ranges, job_index) {
                row.phase = phase.clone();
            }
        }
        Event::JobBuildUpdate { job_index, update } => {
            for row in job_rows(rows, job_ranges, job_index) {
                match &mut row.phase {
                    Phase::Building(progress) => progress.apply(update.clone()),
                    phase if phase.is_active() => {
                        let mut progress = CompileProgress::Starting;
                        progress.apply(update.clone());
                        *phase = Phase::Building(progress);
                    }
                    _ => {}
                }
            }
        }
        Event::JobArtifactCompiled { job_index, target } => {
            for row in job_rows(rows, job_ranges, job_index) {
                if let Phase::Building(progress) = &mut row.phase {
                    progress.apply_artifact(&target);
                }
            }
        }
        Event::JobBuilt {
            job_index,
            queued_from,
        } => {
            for row in job_rows(rows, job_ranges, job_index)
                .iter_mut()
                .skip(queued_from)
            {
                if row.phase.is_active() {
                    row.phase = Phase::QueuedInstall;
                }
            }
        }
        Event::BuildFailed {
            job_index,
            builder,
            error,
        } => {
            let reason = format!("builder {builder} failed");
            for row in job_rows(rows, job_ranges, job_index) {
                let elapsed = now.saturating_duration_since(row.started);
                row.phase = Phase::Skipped {
                    reason: reason.clone(),
                    elapsed,
                };
            }
            deferred.failures.push((builder, error));
        }
        Event::DestInstalling {
            job_index,
            dest_index,
            path,
            index,
            total,
        } => {
            if let Some(row) = dest_row(rows, job_ranges, job_index, dest_index)
            {
                row.phase = Phase::Installing { path, index, total };
            }
        }
        Event::DestDeployed {
            job_index,
            dest_index,
            detail,
        } => {
            if let Some(row) = dest_row(rows, job_ranges, job_index, dest_index)
            {
                let elapsed = now.saturating_duration_since(row.started);
                row.phase = Phase::Deployed { detail, elapsed };
            }
        }
        Event::DestFailed {
            job_index,
            dest_index,
            name,
            error,
        } => {
            if let Some(row) = dest_row(rows, job_ranges, job_index, dest_index)
            {
                let elapsed = now.saturating_duration_since(row.started);
                row.phase = Phase::Failed {
                    reason: first_line(&error),
                    elapsed,
                };
            }
            deferred.failures.push((name, error));
        }
        Event::Warning(message) => deferred.warnings.push(message),
        Event::Finish => return true,
    }
    false
}

fn job_rows<'a>(
    rows: &'a mut [TargetRow],
    job_ranges: &[Range<usize>],
    job_index: usize,
) -> &'a mut [TargetRow] {
    job_ranges
        .get(job_index)
        .and_then(|range| rows.get_mut(range.clone()))
        .unwrap_or(&mut [])
}

fn dest_row<'a>(
    rows: &'a mut [TargetRow],
    job_ranges: &[Range<usize>],
    job_index: usize,
    dest_index: usize,
) -> Option<&'a mut TargetRow> {
    let range = job_ranges.get(job_index)?;
    let index = range.start.checked_add(dest_index)?;
    (index < range.end).then(|| rows.get_mut(index)).flatten()
}

fn first_line(text: &str) -> String {
    let stripped = strip_ansi(text);
    stripped
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map_or_else(|| "failed".into(), sanitize_inline)
}

fn write_frame(
    rows: &[TargetRow],
    style: &Style,
    tick: usize,
    rendered_lines: &mut usize,
    last_body: &mut String,
    now: Instant,
) {
    let (width, _) = output::terminal_size();
    let body = format_body(rows, style, tick, width, now);
    if *rendered_lines == rows.len() && body == *last_body {
        return;
    }
    let mut frame = String::with_capacity(body.len() + 16);
    if *rendered_lines > 0 {
        let _ = write!(frame, "\r\x1b[{}A", *rendered_lines);
    }
    frame.push_str(&body);
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(frame.as_bytes());
    let _ = stdout.flush();
    *rendered_lines = rows.len();
    *last_body = body;
}

#[cfg(test)]
fn format_frame(
    rows: &[TargetRow],
    style: &Style,
    tick: usize,
    previous_lines: usize,
    term_width: usize,
    now: Instant,
) -> String {
    let body = format_body(rows, style, tick, term_width, now);
    if previous_lines > 0 {
        format!("\r\x1b[{previous_lines}A{body}")
    } else {
        body
    }
}

fn format_body(
    rows: &[TargetRow],
    style: &Style,
    tick: usize,
    term_width: usize,
    now: Instant,
) -> String {
    // Stay one column shy of the terminal edge so no row triggers autowrap.
    let usable = term_width.saturating_sub(1).max(1);
    let max_name = rows
        .iter()
        .map(|row| display_width(&sanitize_inline(&row.name)))
        .max()
        .unwrap_or(0);
    let name_width = max_name.clamp(1, (usable / 3).max(8));

    let mut buffer = String::new();
    for row in rows {
        let line = format_row(row, style, tick, name_width, usable, now);
        buffer.push('\r');
        buffer.push_str(&line);
        buffer.push_str("\x1b[K\n");
    }
    buffer
}

fn format_row(
    row: &TargetRow,
    style: &Style,
    tick: usize,
    name_width: usize,
    usable: usize,
    now: Instant,
) -> String {
    let spinner = SPINNER[tick % SPINNER.len()];
    let (symbol, verb, color) = phase_status(&row.phase, spinner);
    let plain_status = format!("{symbol} {verb}");
    let status_pad = STATUS_WIDTH.saturating_sub(2 + verb.len());
    let elapsed_text = format_duration(row.elapsed(now));
    let safe_name = sanitize_inline(&row.name);

    // Extremely narrow terminals drop secondary columns so the line never wraps.
    let min_left = STATUS_WIDTH + 2 + name_width;
    if usable < min_left {
        let compact = format!("{plain_status} {safe_name}");
        return style.paint(&truncate_to_width(&compact, usable), color);
    }

    let status_col = format!(
        "{}{}",
        " ".repeat(status_pad),
        style.paint(&plain_status, color)
    );
    let padded_name = pad_to_width(&safe_name, name_width);
    let name_col = style.paint(&padded_name, "1");

    let right_width = 2 + elapsed_text.len();
    let base_width = min_left;
    if usable <= base_width + 2 {
        return format!("{status_col}  {name_col}");
    }

    let show_elapsed = usable >= base_width + right_width + 2;
    let detail_budget = if show_elapsed {
        usable.saturating_sub(base_width + 2 + right_width)
    } else {
        usable.saturating_sub(base_width + 2)
    };

    let detail_col = format_detail(row, style, detail_budget);
    let mut line = format!("{status_col}  {name_col}");
    if !detail_col.is_empty() {
        line.push_str("  ");
        line.push_str(&detail_col);
    }
    if show_elapsed {
        line.push_str("  ");
        line.push_str(&style.paint(&elapsed_text, "2"));
    }
    line
}

const fn phase_status(
    phase: &Phase,
    spinner: char,
) -> (char, &'static str, &'static str) {
    match phase {
        Phase::Waiting(_) | Phase::QueuedInstall => ('○', "Waiting", "2"),
        Phase::Connecting { .. } => (spinner, "Connecting", "36"),
        Phase::LockingLocal => (spinner, "Locking", "36"),
        Phase::Syncing { .. } => (spinner, "Syncing", "1;36"),
        Phase::Building(_) => (spinner, "Building", "1;36"),
        Phase::Retrieving { .. } => (spinner, "Retrieving", "1;36"),
        Phase::Staging { .. } => (spinner, "Staging", "1;36"),
        Phase::Installing { .. } => (spinner, "Installing", "1;35"),
        Phase::Deployed { .. } => ('✓', "Deployed", "1;32"),
        Phase::Skipped { .. } => ('↷', "Skipped", "1;33"),
        Phase::Failed { .. } => ('✗', "Failed", "1;31"),
    }
}

fn format_detail(row: &TargetRow, style: &Style, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    match &row.phase {
        Phase::Waiting(Some(builder)) => style.paint(
            &truncate_to_width(
                &format!("waiting on {}", sanitize_inline(builder)),
                budget,
            ),
            "2",
        ),
        Phase::Waiting(None) => {
            style.paint(&truncate_to_width("waiting", budget), "2")
        }
        Phase::QueuedInstall => {
            style.paint(&truncate_to_width("queued for install", budget), "2")
        }
        Phase::Connecting { host } => {
            let text = if row.name == *host {
                "acquiring workspace lock".to_owned()
            } else {
                format!("connecting to {}", sanitize_inline(host))
            };
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        Phase::LockingLocal => style.paint(
            &truncate_to_width("acquiring local build lock", budget),
            "2",
        ),
        Phase::Syncing { host } => {
            let text = if row.name == *host {
                "transferring workspace".to_owned()
            } else {
                format!("transferring workspace to {}", sanitize_inline(host))
            };
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        Phase::Building(progress) => {
            format_compile_progress(row, progress, style, budget)
        }
        Phase::Retrieving {
            binary,
            index,
            total,
            host,
        } => {
            let binary = sanitize_inline(binary);
            let mut text = if *total > 1 {
                format!("fetching {binary} ({index}/{total})")
            } else {
                format!("fetching {binary}")
            };
            if row.name != *host {
                let _ = write!(text, " from {}", sanitize_inline(host));
            }
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        Phase::Staging {
            binary,
            index,
            total,
        } => {
            let binary = sanitize_inline(binary);
            let text = if *total > 1 {
                format!("staging {binary} ({index}/{total})")
            } else {
                format!("staging {binary}")
            };
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        Phase::Installing { path, index, total } => {
            let path = sanitize_inline(path);
            let text = if *total > 1 {
                format!("{path} ({index}/{total})")
            } else {
                path
            };
            truncate_to_width(&text, budget)
        }
        Phase::Deployed { detail, .. } => {
            truncate_to_width(&sanitize_inline(detail), budget)
        }
        Phase::Skipped { reason, .. } => style
            .paint(&truncate_to_width(&sanitize_inline(reason), budget), "2"),
        Phase::Failed { reason, .. } => {
            truncate_to_width(&sanitize_inline(reason), budget)
        }
    }
}

fn format_compile_progress(
    row: &TargetRow,
    progress: &CompileProgress,
    style: &Style,
    budget: usize,
) -> String {
    match progress {
        CompileProgress::Starting => {
            let text = if row.name == row.builder {
                "starting build".to_owned()
            } else {
                format!("starting build on {}", sanitize_inline(&row.builder))
            };
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        CompileProgress::Activity(text) => {
            style.paint(&truncate_to_width(&sanitize_inline(text), budget), "2")
        }
        CompileProgress::Artifacts { count, last } => {
            let text =
                format!("compiling {} ({count} built)", sanitize_inline(last));
            style.paint(&truncate_to_width(&text, budget), "2")
        }
        CompileProgress::Percent { verb, percent } => {
            let label = format!("{percent}%");
            let suffix =
                (verb != "Building").then(|| verb.to_ascii_lowercase());
            format_bar_detail(
                usize::from(*percent),
                100,
                &label,
                suffix.as_deref(),
                style,
                budget,
            )
        }
        CompileProgress::Ratio {
            verb,
            done,
            total,
            active,
        } => {
            let count = format!("{done}/{total}");
            let suffix = active.as_deref().map(sanitize_inline).or_else(|| {
                (verb != "Building" && verb != "Checking")
                    .then(|| verb.to_ascii_lowercase())
            });
            format_bar_detail(
                *done,
                *total,
                &count,
                suffix.as_deref(),
                style,
                budget,
            )
        }
    }
}

fn format_bar_detail(
    done: usize,
    total: usize,
    count_label: &str,
    suffix: Option<&str>,
    style: &Style,
    budget: usize,
) -> String {
    let count_width = count_label.len();
    // Need at least `[========] ` (11 cols) + count to draw a readable bar.
    let min_for_bar = 11 + count_width;
    if budget < min_for_bar {
        let fallback = suffix.map_or_else(
            || count_label.to_owned(),
            |text| format!("{count_label}: {text}"),
        );
        return style.paint(&truncate_to_width(&fallback, budget), "1");
    }

    let max_bar = budget.saturating_sub(count_width + 3).min(24);
    let inner_width = (budget / 3).clamp(8, 24).min(max_bar);

    let bar = render_bar(done, total, inner_width, style);
    let mut output = format!("{bar} {}", style.paint(count_label, "1"));
    let used = inner_width + 2 + 1 + count_width;
    let remaining = budget.saturating_sub(used);

    if let Some(text) = suffix
        && remaining >= 4
    {
        let truncated = truncate_to_width(text, remaining - 2);
        output.push_str(&style.paint(&format!(": {truncated}"), "2"));
    }
    output
}

fn render_bar(
    done: usize,
    total: usize,
    inner_width: usize,
    style: &Style,
) -> String {
    let (equals, arrow, spaces) = bar_segments(done, total, inner_width);
    let mut bar = style.paint("[", "2");
    if equals > 0 {
        bar.push_str(&style.paint(&"=".repeat(equals), "32"));
    }
    if arrow {
        bar.push_str(&style.paint(">", "1;32"));
    }
    if spaces > 0 {
        bar.push_str(&" ".repeat(spaces));
    }
    bar.push_str(&style.paint("]", "2"));
    bar
}

fn bar_segments(
    done: usize,
    total: usize,
    inner_width: usize,
) -> (usize, bool, usize) {
    if total == 0 || inner_width == 0 || done == 0 {
        return (0, false, inner_width);
    }
    if done >= total {
        return (inner_width, false, 0);
    }
    let scaled = (done as u128 * inner_width as u128) / total as u128;
    let filled = usize::try_from(scaled)
        .unwrap_or(inner_width)
        .clamp(1, inner_width);
    (filled - 1, true, inner_width - filled)
}

fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds >= 60 {
        format!("{}m {:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{:.1}s", duration.as_secs_f64())
    }
}

/// Collapse control characters and newlines so untrusted subprocess strings
/// cannot corrupt single-line terminal cursor positioning.
fn sanitize_inline(text: &str) -> String {
    let stripped = strip_ansi(text);
    let mut out = String::with_capacity(stripped.len());
    let mut last_space = false;
    for character in stripped.chars() {
        if character.is_control() {
            if !last_space && !out.is_empty() {
                out.push(' ');
                last_space = true;
            }
        } else {
            out.push(character);
            last_space = character == ' ';
        }
    }
    out.trim_end().to_owned()
}

fn pad_to_width(text: &str, width: usize) -> String {
    let truncated = truncate_to_width(text, width);
    let current = display_width(&truncated);
    if current < width {
        format!("{truncated}{}", " ".repeat(width - current))
    } else {
        truncated
    }
}

fn truncate_to_width(text: &str, max_width: usize) -> String {
    if display_width(text) <= max_width {
        return text.to_owned();
    }
    if max_width == 0 {
        return String::new();
    }
    if max_width == 1 {
        return "…".into();
    }
    let target = max_width - 1;
    let mut used = 0;
    let mut result = String::new();
    for character in text.chars() {
        let width = char_width(character);
        if used + width > target {
            break;
        }
        result.push(character);
        used += width;
    }
    result.push('…');
    result
}

fn display_width(text: &str) -> usize {
    text.chars().map(char_width).sum()
}

/// Conservative terminal cell width for printable characters so rows never
/// overflow the terminal edge and break ANSI cursor-up math.
const fn char_width(character: char) -> usize {
    let code = character as u32;
    if character.is_ascii() {
        return if character.is_control() { 0 } else { 1 };
    }
    if matches!(code, 0x0300..=0x036f | 0xfe00..=0xfe0f | 0x200b..=0x200f) {
        return 0;
    }
    if matches!(
        character,
        '⠋'
            ..='⠏'
                | '✓'
                | '✗'
                | '○'
                | '↷'
                | '…'
                | '▸'
                | '↻'
                | '◇'
                | '│'
                | '─'
    ) {
        return 1;
    }
    if matches!(
        code,
        0x1100..=0x115f
            | 0x2e80..=0xa4cf
            | 0xac00..=0xd7a3
            | 0xf900..=0xfaff
            | 0xfe10..=0xfe19
            | 0xfe30..=0xfe6f
            | 0xff00..=0xff60
            | 0xffe0..=0xffe6
            | 0x1f300..=0x1faff
    ) {
        return 2;
    }
    1
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn parses_cargo_progress_ratios_and_active_crates() {
        assert_eq!(
            parse_cargo_stderr(
                "    Building [===>                ] 3/12: serde, tokio       "
            ),
            Some(BuildUpdate::Ratio {
                verb: "Building".into(),
                done: 3,
                total: 12,
                active: Some("serde, tokio".into()),
            })
        );
        assert_eq!(
            parse_cargo_stderr("    Building [            ] 0/1"),
            Some(BuildUpdate::Ratio {
                verb: "Building".into(),
                done: 0,
                total: 1,
                active: None,
            })
        );
        assert_eq!(
            parse_cargo_stderr(
                "\x1b[K\x1b[1m\x1b[96m    Building\x1b[0m [=====>   ] 4/7: demo(bin)   "
            ),
            Some(BuildUpdate::Ratio {
                verb: "Building".into(),
                done: 4,
                total: 7,
                active: Some("demo(bin)".into()),
            })
        );
    }

    #[test]
    fn parses_percentage_and_status_lines_without_matching_errors() {
        assert_eq!(
            parse_cargo_stderr("    Fetching [=====>      ] 42.75%"),
            Some(BuildUpdate::Percent {
                verb: "Fetching".into(),
                percent: 42,
            })
        );
        assert_eq!(
            parse_cargo_stderr("   Compiling demo v0.1.0 (/work/demo)"),
            Some(BuildUpdate::Compiling("demo".into()))
        );
        assert_eq!(
            parse_cargo_stderr(
                "    Finished `release` profile [optimized] target(s) in 1.2s"
            ),
            Some(BuildUpdate::Finished)
        );
        assert_eq!(
            parse_cargo_stderr(
                "    Blocking waiting for file lock on build directory"
            ),
            Some(BuildUpdate::Activity("waiting for cargo lock".into()))
        );
        assert_eq!(parse_cargo_stderr("error[E0308]: mismatched types"), None);
        assert!(!is_transient_progress("error[E0308]: mismatched types"));
        assert!(is_transient_progress(
            "    Building [===>     ] 1/5: demo(bin)"
        ));
    }

    #[test]
    fn strips_csi_and_osc_escape_sequences() {
        assert_eq!(
            strip_ansi("\x1b]9;4;1;50\x1b\\\x1b[1;96mBuilding\x1b[0m 1/2"),
            "Building 1/2"
        );
        assert_eq!(strip_ansi("\x1b]0;title\x07plain text"), "plain text");
    }

    #[test]
    fn compile_progress_does_not_regress_from_ratio_on_compiling_lines() {
        let mut progress = CompileProgress::Starting;
        progress.apply(BuildUpdate::Ratio {
            verb: "Building".into(),
            done: 3,
            total: 10,
            active: Some("serde".into()),
        });
        progress.apply(BuildUpdate::Compiling("tokio".into()));
        assert!(matches!(
            progress,
            CompileProgress::Ratio {
                done: 3,
                total: 10,
                ..
            }
        ));
        progress.apply(BuildUpdate::Finished);
        assert!(matches!(
            progress,
            CompileProgress::Ratio {
                done: 10,
                total: 10,
                active: None,
                ..
            }
        ));
    }

    #[test]
    fn bar_segments_always_fill_exact_width() {
        for width in [1_usize, 8, 16, 24] {
            for total in [1_usize, 7, 100] {
                for done in [0, 1, total / 2, total.saturating_sub(1), total] {
                    let (eq, arrow, spaces) = bar_segments(done, total, width);
                    assert_eq!(eq + usize::from(arrow) + spaces, width);
                }
            }
        }
    }

    #[test]
    fn rendered_rows_never_exceed_terminal_width() {
        let now = Instant::now();
        let rows = vec![
            TargetRow {
                name: "hydra".into(),
                builder: "linux-x86".into(),
                started: now,
                phase: Phase::Building(CompileProgress::Ratio {
                    verb: "Building".into(),
                    done: 14,
                    total: 28,
                    active: Some(
                        "serde, tokio, clap_builder, proc-macro2(build.rs)"
                            .into(),
                    ),
                }),
            },
            TargetRow {
                name: "very-long-target-name-here".into(),
                builder: "linux-arm".into(),
                started: now,
                phase: Phase::Failed {
                    reason: "install failed: \x1b[31mcontrol\nnewline\tchars"
                        .into(),
                    elapsed: Duration::from_secs(65),
                },
            },
        ];
        for style in [
            Style::new(true, Some(OsStr::new("xterm-256color")), false),
            Style::new(true, Some(OsStr::new("xterm-256color")), true),
        ] {
            for width in [15, 30, 45, 80, 120] {
                let frame = format_frame(&rows, &style, 3, 2, width, now);
                assert!(frame.starts_with("\r\x1b[2A"));
                for line in frame.trim_start_matches("\r\x1b[2A").lines() {
                    let visible = strip_ansi(line.trim_start_matches('\r'));
                    assert!(
                        display_width(&visible) < width,
                        "width={width} visible={visible:?} cols={}",
                        display_width(&visible)
                    );
                    assert!(!visible.chars().any(char::is_control));
                }
            }
        }
    }

    #[test]
    fn frame_uses_ansi_colors_only_when_enabled() {
        let now = Instant::now();
        let rows = vec![TargetRow {
            name: "m4".into(),
            builder: "m4".into(),
            started: now,
            phase: Phase::Deployed {
                detail: "~/.local/bin/app".into(),
                elapsed: Duration::from_millis(2400),
            },
        }];
        let colored =
            Style::new(true, Some(OsStr::new("xterm-256color")), false);
        let frame = format_frame(&rows, &colored, 0, 0, 80, now);
        assert!(frame.contains("\x1b[1;32m✓ Deployed\x1b[0m"));
        assert!(frame.contains("2.4s"));

        let no_color =
            Style::new(true, Some(OsStr::new("xterm-256color")), true);
        let plain_frame = format_frame(&rows, &no_color, 0, 0, 80, now);
        assert!(plain_frame.contains("✓ Deployed"));
        assert!(!plain_frame.contains("\x1b[1;32m"));
    }

    #[test]
    fn events_advance_build_progress_and_freeze_terminal_elapsed() {
        let start = Instant::now();
        let later = start + Duration::from_secs(2);
        let much_later = start + Duration::from_secs(10);
        let mut rows = vec![
            TargetRow {
                name: "a".into(),
                builder: "one".into(),
                started: start,
                phase: Phase::Waiting(Some("one".into())),
            },
            TargetRow {
                name: "b".into(),
                builder: "one".into(),
                started: start,
                phase: Phase::Waiting(Some("one".into())),
            },
        ];
        let range = 0..2;
        let ranges = std::slice::from_ref(&range);
        let mut deferred = DeferredOutput::default();
        let send =
            |rows: &mut [TargetRow], deferred: &mut DeferredOutput, event| {
                apply_event(event, rows, ranges, deferred, later)
            };

        send(
            &mut rows,
            &mut deferred,
            Event::JobPhase {
                job_index: 0,
                phase: Phase::Syncing {
                    host: "builder1".into(),
                },
            },
        );
        assert!(matches!(rows[0].phase, Phase::Syncing { .. }));
        assert!(matches!(rows[1].phase, Phase::Syncing { .. }));

        send(
            &mut rows,
            &mut deferred,
            Event::JobPhase {
                job_index: 0,
                phase: Phase::Building(CompileProgress::Starting),
            },
        );
        send(
            &mut rows,
            &mut deferred,
            Event::JobArtifactCompiled {
                job_index: 0,
                target: "dep".into(),
            },
        );
        assert!(matches!(
            rows[0].phase,
            Phase::Building(CompileProgress::Artifacts { count: 1, .. })
        ));
        send(
            &mut rows,
            &mut deferred,
            Event::JobBuildUpdate {
                job_index: 0,
                update: BuildUpdate::Ratio {
                    verb: "Building".into(),
                    done: 2,
                    total: 4,
                    active: Some("app(bin)".into()),
                },
            },
        );
        // Artifact fallback does not clobber an explicit Cargo ratio.
        send(
            &mut rows,
            &mut deferred,
            Event::JobArtifactCompiled {
                job_index: 0,
                target: "app".into(),
            },
        );
        assert!(matches!(
            rows[0].phase,
            Phase::Building(CompileProgress::Ratio {
                done: 2,
                total: 4,
                ..
            })
        ));
        send(
            &mut rows,
            &mut deferred,
            Event::DestDeployed {
                job_index: 0,
                dest_index: 0,
                detail: "~/bin/app".into(),
            },
        );
        // Terminal rows keep their completion duration instead of ticking.
        assert_eq!(rows[0].elapsed(much_later), Duration::from_secs(2));
        assert_eq!(rows[1].elapsed(much_later), Duration::from_secs(10));
    }

    #[test]
    fn events_record_failures_skips_and_warnings() {
        let start = Instant::now();
        let later = start + Duration::from_secs(2);
        let mut rows = vec![
            TargetRow {
                name: "b".into(),
                builder: "one".into(),
                started: start,
                phase: Phase::Waiting(Some("one".into())),
            },
            TargetRow {
                name: "c".into(),
                builder: "two".into(),
                started: start,
                phase: Phase::Waiting(Some("two".into())),
            },
        ];
        let ranges = [0..1, 1..2];
        let mut deferred = DeferredOutput::default();

        apply_event(
            Event::DestFailed {
                job_index: 0,
                dest_index: 0,
                name: "b".into(),
                error: "ssh exited\nmore detail".into(),
            },
            &mut rows,
            &ranges,
            &mut deferred,
            later,
        );
        apply_event(
            Event::BuildFailed {
                job_index: 1,
                builder: "two".into(),
                error: "compile failed".into(),
            },
            &mut rows,
            &ranges,
            &mut deferred,
            later,
        );
        apply_event(
            Event::Warning("lock retained".into()),
            &mut rows,
            &ranges,
            &mut deferred,
            later,
        );

        assert!(matches!(
            &rows[0].phase,
            Phase::Failed { reason, .. } if reason == "ssh exited"
        ));
        assert!(matches!(
            &rows[1].phase,
            Phase::Skipped { reason, .. } if reason == "builder two failed"
        ));
        assert_eq!(deferred.warnings, ["lock retained"]);
        assert_eq!(deferred.failures.len(), 2);
        assert!(apply_event(
            Event::Finish,
            &mut rows,
            &ranges,
            &mut deferred,
            later,
        ));
    }
}
