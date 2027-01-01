//! What the command line and the daemon say to each other: one JSON object per
//! line over a local socket.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::core::load::{GpuBy, RunLoad, Sample};
use crate::core::model::{JobId, Level, State};
use crate::core::shares::Shares;
use crate::core::units::{gb, size, time};
use crate::files::Environment;
use crate::mac::others::Outside;
use crate::name::{NAME, VERSION};
use crate::ports::{Alarm, LeftAlone, StoreError};
use crate::sched::{LET_GO, MachineState, Overview, Refusal, Retry, View};

/// One submission, environment included, may not be larger than this.
pub const MAX_REQUEST: u64 = 1024 * 1024;

/// Goes up when either side could misunderstand the other. A scheduler of an
/// earlier version would overlook what it does not know, so whoever asks for
/// something newer says so.
///
/// 2: shares, and what kind of job it is.
/// 3: all settings.
pub const PROTOCOL: u32 = 3;
/// What every scheduler understands, for all other requests.
const FIRST_PROTOCOL: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    pub protocol: u32,
    pub version: String,
    pub request: Request,
}

impl Envelope {
    pub fn new(request: Request) -> Self {
        Envelope {
            protocol: request.protocol(),
            version: VERSION.into(),
            request,
        }
    }

    /// The version is checked before anything else, because whoever speaks
    /// another one may well ask for something that we have never heard of.
    pub fn open(line: &[u8]) -> Result<Request, ErrorReply> {
        #[derive(Deserialize)]
        struct Head {
            #[serde(default)]
            protocol: u32,
        }
        let other_version = |why: &str| {
            ErrorReply::new(
                "version_mismatch",
                format!(
                    "the scheduler has version {VERSION}, and this request comes from another one{why}"
                ),
                "start the program that has asked anew, so that it uses the same version",
            )
        };
        let bad = |e: serde_json::Error| {
            let what = e.to_string();
            if what.starts_with("missing field") {
                ErrorReply::missing_field(what)
            } else if what.starts_with("unknown field") {
                other_version(&format!(", because of an {what}"))
            } else {
                ErrorReply::bad_value(what)
            }
        };
        let head: Head = serde_json::from_slice(line).map_err(bad)?;
        if !(FIRST_PROTOCOL..=PROTOCOL).contains(&head.protocol) {
            return Err(other_version(""));
        }
        let envelope: Envelope = serde_json::from_slice(line).map_err(bad)?;
        Ok(envelope.request)
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Submit(Box<Submit>),
    Status {
        job: JobId,
    },
    List {
        state: Option<State>,
        limit: Option<usize>,
    },
    Wait {
        job: JobId,
        timeout_ms: Option<u64>,
    },
    Cancel {
        job: JobId,
        who: String,
        force: bool,
    },
    Retry {
        job: JobId,
        seen: Option<u32>,
        need_mb: Option<u64>,
        stop_mb: Option<u64>,
        #[serde(default, skip_serializing_if = "Shares::is_empty")]
        shares: Shares,
    },
    Level {
        job: JobId,
        level: Level,
        who: String,
    },
    // With brackets, or keys that nobody knows would be ignored here.
    Reload {},
    GpuResume {
        reset: bool,
        who: String,
    },
    /// For tests: see `Scheduler::rerun` and `Scheduler::stop_for_memory`.
    Rerun {
        job: JobId,
    },
    StopForMemory {
        job: JobId,
    },
    Machine {},
    Settings {},
}

impl Request {
    pub fn retry(job: JobId, wish: Retry) -> Self {
        Request::Retry {
            job,
            seen: wish.seen,
            need_mb: wish.need_mb,
            stop_mb: wish.stop_mb,
            shares: wish.shares,
        }
    }

    fn protocol(&self) -> u32 {
        match self {
            Request::Settings {} => 3,
            Request::Submit(submit) if !submit.shares.is_empty() || submit.kind.is_some() => 2,
            Request::Retry { shares, .. } if !shares.is_empty() => 2,
            _ => FIRST_PROTOCOL,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submit {
    pub command: Vec<String>,
    pub cwd: String,
    pub need_mb: u64,
    pub stop_mb: Option<u64>,
    pub remind_secs: Option<u64>,
    pub level: Level,
    pub can_stop: bool,
    pub uses_gpu: bool,
    #[serde(default, skip_serializing_if = "Shares::is_empty")]
    pub shares: Shares,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub request_id: String,
    pub submitted_by: String,
    pub env: Environment,
    /// Whoever takes the request has looked for its folder, in vain.
    #[serde(skip)]
    pub folder_is_gone: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    /// The request has arrived; the answer follows later.
    Received {
        version: String,
    },
    Job(Box<JobReply>),
    List(Box<ListReply>),
    Machine(Box<MachineReply>),
    Settings(Box<SettingsReply>),
    Done(DoneReply),
    Error(ErrorReply),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct JobReply {
    pub job: JobId,
    pub state: State,
    pub finished: bool,
    pub reason: String,
    pub command: Vec<String>,
    pub cwd: String,
    pub submitted_by: String,
    /// The one that counts, after folders and by hand.
    pub level: Level,
    pub submitted_level: Level,
    pub need_gb: f64,
    /// What the next run asks for, if the last one needed more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asks_for_gb: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_above_gb: Option<f64>,
    pub can_stop: bool,
    pub uses_gpu: bool,
    #[serde(default, skip_serializing_if = "Shares::is_empty")]
    pub shares: Shares,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Whether it is stopped when memory runs out.
    pub auto_stop: bool,

    /// While it waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_by_gb: Option<f64>,
    /// These have to end first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits_for: Vec<JobId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waited_secs: Option<u64>,
    /// So many that came later have started before it.
    pub passed_over: u32,
    /// The programs outside of the queue that use the most memory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outside: Vec<Outside>,

    /// Number of the latest run that has really been started, or is starting.
    pub attempt: u32,
    pub phase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ran_secs: Option<u64>,
    /// Since the last output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silent_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_gb: Option<f64>,
    /// `false`: some of its processes could not be read, so it is more.
    pub used_is_all: bool,
    /// How busy the whole machine is, while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load: Option<LoadReply>,
    /// How busy the whole machine was during the last run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_of_run: Option<RunLoad>,
    pub peak_gb: f64,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub supervisor_pid: Option<i32>,
    pub processes: usize,
    /// Those of them that are not stopped, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_alone: Vec<LeftAlone>,
    pub memory_stops: u32,
    pub interruptions: u32,
    pub log: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub last_lines: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alarms: Vec<Alarm>,
    /// What whoever has submitted it should know.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// What earlier runs of the same kind tell, once it has finished.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advice: Vec<String>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Longest {
    pub job: JobId,
    pub waited_secs: u64,
    /// So many that came later have started before it.
    pub passed_over: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ListReply {
    pub running: Vec<JobReply>,
    pub queued: Vec<JobReply>,
    pub finished: Vec<JobReply>,
    /// So many jobs there are in each state, shown or not.
    pub totals: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub longest_waiting: Option<Longest>,
    pub alarms: Vec<Alarm>,
    pub config: ConfigReply,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ConfigReply {
    /// Who goes first is decided by these rules, from left to right.
    pub order: Vec<String>,
    /// The file has been changed since, and `reload` has not been run.
    pub changed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Nobody has chosen it.
    Default,
    File,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answerer {
    Scheduler,
    /// It could not be asked.
    Files,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SettingReply {
    pub name: String,
    /// What counts, as it can stand in the file.
    pub value: Value,
    pub from: Source,
    /// What it is on this machine if nobody chooses. Shares that somebody has
    /// added have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// What comes of it at the moment, if that is something else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub now: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SettingsReply {
    pub answered_by: Answerer,
    /// Of whoever has answered.
    pub version: String,
    /// Where they can be changed.
    pub file: String,
    /// It has been changed since, and `reload` has not been run.
    pub changed: bool,
    pub settings: Vec<SettingReply>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// How busy the whole machine is. What cannot be read is `null`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LoadReply {
    pub cpu_pct: Option<f64>,
    pub gpu_pct: Option<f64>,
    /// When it was read.
    pub at: Option<i64>,
    /// It is the percentage that macOS shows, which can be higher than the time
    /// that the GPU works for all programs together.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub gpu_by_macos: bool,
}

impl LoadReply {
    pub fn new(sample: &Sample, at: i64) -> Self {
        LoadReply {
            cpu_pct: sample.cpu_pct,
            gpu_pct: sample.gpu_pct,
            at: Some(at),
            gpu_by_macos: sample.gpu_by == Some(GpuBy::System),
        }
    }
}

/// One kind of share, and which jobs have some of it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShareReply {
    pub total: u32,
    pub taken: u64,
    pub jobs: Vec<JobId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GpuReply {
    /// So many jobs may be on the GPU at the same time, and why.
    pub slots: u32,
    pub why: String,
    /// All that have a share of it.
    pub running: usize,
    pub used_gb: f64,
    pub limit_gb: Option<f64>,
}

/// What earlier runs of one kind of job tell about the latest one.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdviceReply {
    pub kind: String,
    pub job: JobId,
    pub advice: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MachineReply {
    pub version: String,
    pub process: u32,
    pub unique: Option<u64>,
    pub total_gb: f64,
    pub reserve_gb: f64,
    pub available_gb: Option<f64>,
    /// `none`, `yellow`, `red` or `critical`.
    pub danger: Option<String>,
    /// Why no job at all may start right now, if some are waiting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed: Option<String>,
    pub disk_free_gb: Option<f64>,
    #[serde(default)]
    pub load: LoadReply,
    pub gpu: GpuReply,
    #[serde(default)]
    pub shares: BTreeMap<String, ShareReply>,
    pub alarms: Vec<Alarm>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub advice: Vec<AdviceReply>,
    pub config: ConfigReply,
    pub clients_waiting: usize,
}

/// For requests that are not about one job.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DoneReply {
    pub message: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hints: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ErrorReply {
    pub code: String,
    pub message: String,
    pub advice: String,
    /// The one that this is about, if it is not the one that was asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<JobId>,
}

impl ErrorReply {
    pub fn new(code: &str, message: impl Into<String>, advice: &str) -> Self {
        ErrorReply {
            code: code.into(),
            message: message.into(),
            advice: advice.into(),
            job: None,
        }
    }

    pub fn starting() -> Self {
        Self::new(
            "starting",
            "the scheduler has just started and is checking what is still running",
            "ask again in a few seconds; submit again with the same request id",
        )
    }

    /// The scheduler cannot begin without a ledger that it can write to.
    pub fn no_ledger(error: &StoreError) -> Self {
        Self::new(
            "cannot_save",
            format!(
                "nothing starts and nothing is accepted, because the ledger cannot be written: {error}"
            ),
            "make room on the disk; it goes on by itself within seconds",
        )
    }

    pub fn bad_value(message: impl Into<String>) -> Self {
        Self::new("bad_value", message, "correct it and try again")
    }

    pub fn missing_field(message: impl Into<String>) -> Self {
        Self::new("missing_field", message, "add it and try again")
    }

    pub fn too_big() -> Self {
        Self::bad_value("the request is larger than 1 MB, environment included")
    }

    pub fn too_old(ledger: &StoreError) -> Self {
        Self::new(
            "daemon_too_old",
            format!("{ledger} (version {VERSION})"),
            "put the newer version back; trying again does not help",
        )
    }
}

impl From<Refusal> for ErrorReply {
    fn from(refusal: Refusal) -> Self {
        match refusal {
            Refusal::NotFound => Self::new("not_found", "there is no such job", "list the jobs"),
            Refusal::NotFinished => Self::new(
                "not_finished",
                "the job has not finished",
                "nothing to do, just wait",
            ),
            Refusal::AlreadySucceeded => Self::new(
                "already_succeeded",
                "the job has succeeded",
                "submit it again to run it once more",
            ),
            Refusal::AlreadyFinished => Self::new(
                "already_finished",
                "the job has finished",
                "nothing to change any more; use `retry` or submit it again to run it once more",
            ),
            Refusal::TooLarge { need_mb, most_mb } => Self::new(
                "too_large",
                format!(
                    "the job asks for {}, and jobs can have at most {} on this machine",
                    size(need_mb),
                    size(most_mb)
                ),
                "make the job smaller; asking again does not help",
            ),
            Refusal::QueueFull(most) => Self::new(
                "queue_full",
                format!("{most} jobs have not finished yet, and that is the limit"),
                "wait until some have finished; do not keep trying",
            ),
            Refusal::BadValue(what) => Self::bad_value(what),
            Refusal::RequestIdConflict(job) => ErrorReply {
                job: Some(job),
                ..Self::new(
                    "request_id_conflict",
                    format!("this request id belongs to job {job}, which is different"),
                    "look at that job first; use a new request id only for different work",
                )
            },
            Refusal::MayNotBeStopped => Self::new(
                "may_not_be_stopped",
                "the job uses the GPU or is marked as not safe to stop",
                "nothing to do",
            ),
            Refusal::StillRunning(n) => Self::new(
                "still_running",
                format!("run {n} is still alive, so no other copy was started"),
                "wait for it or cancel it",
            ),
            Refusal::Slow => Self::new(
                "disk_slow",
                "the disk takes too long, so it is not known yet whether this was accepted",
                "ask again in a few seconds; submit again only with the same request id",
            ),
            Refusal::CannotSave(why) => Self::new(
                "cannot_save",
                format!("the ledger cannot be written, nothing was accepted: {why}"),
                "make room on the disk, then send the same request id again",
            ),
        }
    }
}

impl JobReply {
    pub fn new(view: &View, home: &crate::paths::Home) -> Self {
        let job = &view.entry.job;
        let attempt = view.entry.attempt.as_ref();
        let reason = if view.note.is_empty() {
            job.reason.clone()
        } else {
            format!("{}: {}", job.reason, view.note)
        };
        let secs = |ms: Option<u64>| ms.map(|ms| ms / 1_000);
        let ended = attempt.and_then(|a| Some(a.ended_at? - a.started_at?));
        let waits = job.state.is_waiting();
        JobReply {
            job: job.id,
            state: job.state,
            finished: job.state.is_finished(),
            reason,
            command: job.command.clone(),
            cwd: job.cwd.clone(),
            submitted_by: job.submitted_by.clone(),
            level: view.level,
            submitted_level: job.level,
            need_gb: gb(job.need_mb),
            asks_for_gb: (waits && job.ask_mb != job.need_mb).then(|| gb(job.ask_mb)),
            stop_above_gb: job.stop_mb.map(gb),
            can_stop: job.can_stop,
            uses_gpu: job.uses_gpu,
            shares: job.shares.clone(),
            kind: job.kind.clone(),
            auto_stop: view.auto_stop,
            ahead: view.ahead,
            short_by_gb: view.short_mb.map(gb),
            waits_for: view.after.clone(),
            waited_secs: secs(view.waited_ms),
            passed_over: job.line.passed_over,
            outside: Vec::new(),
            attempt: job.last_attempt,
            phase: attempt.map(|a| a.phase.as_str().to_owned()),
            ran_secs: secs(view.ran_ms.or(ended.and_then(|ms| u64::try_from(ms).ok()))),
            silent_secs: None,
            used_gb: view.used_mb.map(gb),
            used_is_all: view.used_is_all,
            load: None,
            load_of_run: None,
            peak_gb: gb(attempt.map_or(0, |a| a.peak_mb)),
            exit_code: attempt.and_then(|a| a.exit_code),
            signal: attempt.and_then(|a| a.signal),
            supervisor_pid: attempt.and_then(|a| a.supervisor_pid),
            processes: view.members,
            left_alone: view.left_alone.clone(),
            memory_stops: job.memory_stops,
            interruptions: job.interruptions,
            log: attempt.map(|a| home.job(job.id).log(a.n).to_string_lossy().into_owned()),
            last_lines: Vec::new(),
            alarms: view.alarms.clone(),
            notes: job.let_go.then(|| LET_GO.into()).into_iter().collect(),
            advice: Vec::new(),
            updated_at: job.updated_at,
        }
    }

    /// Whoever takes the same id for something new must not take what this job
    /// has done for the answer.
    pub fn was_sent_before(&mut self, secs: u64) {
        let ago = time(secs);
        self.notes.insert(
            0,
            format!(
                "this request id already belongs to job {}, submitted {ago} ago, so nothing new was started. New work needs a new id; `retry` runs a job again that has failed",
                self.job
            ),
        );
    }

    /// What nobody would expect about a job that has just been submitted.
    pub fn explain(&mut self, levels_are_idle: Option<&str>) {
        let mut say = |text: String| self.notes.push(text);
        if !self.can_stop {
            say("it is not stopped when memory runs out, and never run again by itself".into());
        } else if !self.auto_stop {
            say(format!(
                "it uses the GPU, so it is not stopped when memory runs out. After an ordinary restart of the machine it runs again by itself, after a crash or a power failure only with `{NAME} retry`"
            ));
        }
        if let Some(why) = levels_are_idle.filter(|_| self.submitted_level != Level::Normal) {
            say(format!(
                "its level has no effect on who goes first, because {why} in `order` in the configuration"
            ));
        }
    }
}

impl ListReply {
    pub fn new(all: &Overview, config: ConfigReply, home: &crate::paths::Home) -> Self {
        let jobs = |views: &[View]| views.iter().map(|v| JobReply::new(v, home)).collect();
        ListReply {
            running: jobs(&all.running),
            queued: jobs(&all.queued),
            finished: jobs(&all.finished),
            totals: all
                .totals
                .iter()
                .map(|(state, n)| (state.as_str().to_owned(), *n))
                .collect(),
            longest_waiting: all.longest.map(|(job, ms, passed_over)| Longest {
                job,
                waited_secs: ms / 1_000,
                passed_over,
            }),
            alarms: all.alarms.clone(),
            config,
        }
    }
}

impl MachineReply {
    pub fn new(m: MachineState, unique: Option<u64>, config: ConfigReply, waiting: usize) -> Self {
        MachineReply {
            version: VERSION.into(),
            process: std::process::id(),
            unique,
            total_gb: gb(m.total_mb),
            reserve_gb: gb(m.reserve_mb),
            available_gb: m.available_mb.map(gb),
            danger: m.danger.map(|d| d.as_str().to_owned()),
            closed: m.closed,
            disk_free_gb: m.disk_free_mb.map(gb),
            load: LoadReply::default(),
            gpu: GpuReply {
                slots: m.gpu.slots,
                why: m.gpu.why,
                running: m.gpu.running,
                used_gb: gb(m.gpu.used_mb),
                limit_gb: m.gpu.limit_mb.map(gb),
            },
            shares: m
                .shares
                .into_iter()
                .map(|share| {
                    let reply = ShareReply {
                        total: share.total,
                        taken: share.taken,
                        jobs: share.by,
                    };
                    (share.name, reply)
                })
                .collect(),
            alarms: m.alarms,
            advice: Vec::new(),
            config,
            clients_waiting: waiting,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whoever_speaks_another_version_is_told_so() {
        let code = |line: &str| Envelope::open(line.as_bytes()).unwrap_err().code;
        let other = r#"{"protocol":4,"version":"9","request":{"op":"dance"}}"#;
        assert_eq!(code(other), "version_mismatch");
        assert_eq!(code(r#"{"op":"machine"}"#), "version_mismatch");
        let unknown = other.replace(":4,", ":1,");
        assert_eq!(code(&unknown), "bad_value");
        let half = unknown.replace(r#""op":"dance""#, r#""op":"wait""#);
        assert_eq!(code(&half), "missing_field");
        assert_eq!(code("hello"), "bad_value");
        let own = serde_json::to_vec(&Envelope::new(Request::Machine {})).unwrap();
        assert!(matches!(Envelope::open(&own), Ok(Request::Machine {})));
    }
}
