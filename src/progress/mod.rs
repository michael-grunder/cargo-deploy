//! Live deployment progress.
//!
//! Workers report phase changes through [`JobProgress`]. On a capable
//! terminal a single renderer thread owns stdout and rewrites one line per
//! destination; otherwise each report prints one plain line. Diagnostics
//! raised while the live frame is on screen are deferred so they do not
//! corrupt it.

use std::{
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

pub mod parse;
mod render;

use parse::{BuildUpdate, parse_cargo_stderr, strip_ansi};
use render::{sanitize_inline, write_frame};

const TICK_INTERVAL: Duration = Duration::from_millis(80);
const PROGRESS_REDRAW_INTERVAL: Duration = Duration::from_millis(30);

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
    Live(&'static Style),
}

impl Reporter {
    pub fn detect(plan: &Plan, verbose: bool) -> Self {
        let style = output::stdout_style();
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

#[cfg(test)]
mod tests {
    use super::*;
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
