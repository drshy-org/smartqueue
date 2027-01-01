//! The words the rest of the program uses for jobs and runs.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::shares::{GPU, Shares};

pub type JobId = i64;

macro_rules! names {
    ($type:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(
            Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(rename_all = "snake_case")]
        pub enum $type { $($variant),+ }

        impl $type {
            pub const ALL: &'static [$type] = &[$($type::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self { $($type::$variant => $text),+ }
            }

            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some($type::$variant),)+ _ => None }
            }
        }
    };
}

names!(State {
    Queued => "queued",
    Running => "running",
    Stopping => "stopping",
    Requeued => "requeued",
    Succeeded => "succeeded",
    Failed => "failed",
    Interrupted => "interrupted",
    GaveUp => "gave_up",
    Cancelled => "cancelled",
});

impl State {
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            State::Succeeded
                | State::Failed
                | State::Interrupted
                | State::GaveUp
                | State::Cancelled
        )
    }

    pub fn is_waiting(self) -> bool {
        matches!(self, State::Queued | State::Requeued)
    }
}

// First comes first.
names!(Level {
    Urgent => "urgent",
    High => "high",
    Normal => "normal",
    Low => "low",
});

impl Level {
    pub fn raised(self) -> Self {
        match self {
            Level::Urgent | Level::High => Level::Urgent,
            Level::Normal => Level::High,
            Level::Low => Level::Normal,
        }
    }

    pub fn lowered(self) -> Self {
        match self {
            Level::Urgent => Level::High,
            Level::High => Level::Normal,
            Level::Normal | Level::Low => Level::Low,
        }
    }
}

names!(Phase {
    // The run has a number and a supervisor may or may not exist yet.
    Starting => "starting",
    Running => "running",
    Ended => "ended",
    // The run was withdrawn before its command ever started.
    Void => "void",
});

names!(StopWhy {
    Memory => "memory",
    OverLimit => "over_limit",
    Cancel => "cancel",
    // Why was only in a ledger that is gone.
    Forgotten => "forgotten",
});

/// How the command of one run ended, as saved by its supervisor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ending {
    /// The command could not be started at all (not found, no such folder).
    NotStarted {
        why: String,
    },
    /// macOS had no room for another process, for longer than anybody wants to
    /// wait for it. That says nothing about the command.
    NoRoom {
        why: String,
    },
    /// The supervisor was told to stop before it had started the command.
    StoppedBeforeStart,
    /// `after_stop`: the command was still alive when the supervisor received
    /// the request to stop. If it was already gone, its own result counts.
    Exited {
        code: i32,
        after_stop: bool,
    },
    Signalled {
        signal: i32,
        after_stop: bool,
    },
}

/// A request to stop one run. It is in the ledger before anyone is signalled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    pub why: StopWhy,
    pub who: String,
    /// Kill whatever is left when the grace period is over.
    pub force: bool,
    pub grace_secs: u32,
    /// What the machine and the job looked like at that moment.
    pub numbers: String,
    pub asked_at: i64,
    pub done_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub n: u32,
    pub phase: Phase,
    /// The boot during which this run was started.
    pub boot_id: String,
    pub supervisor_pid: Option<i32>,
    pub created_at: i64,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub stop: Option<Stop>,
    /// What this run was expected to need when it began.
    pub asked_mb: u64,
    /// What is set aside for it. Grows if it uses more than it asked for.
    pub held_mb: u64,
    /// The most that it has been seen to use.
    pub peak_mb: u64,
    /// The scheduler was started again meanwhile, so it may have used more.
    pub partly_seen: bool,
    /// By the clock that starts with the machine, see `Clock::elapsed_ms`.
    pub began_ms: u64,
}

impl Attempt {
    pub fn is_active(&self) -> bool {
        matches!(self.phase, Phase::Starting | Phase::Running)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub id: JobId,
    pub request_id: String,
    pub command: Vec<String>,
    pub cwd: String,
    /// The most memory that it will use, says whoever has submitted it, or run
    /// it again with another number.
    pub need_mb: u64,
    /// What its next run will ask for: more, if the last one needed more.
    pub ask_mb: u64,
    /// If it uses more than this it is to be stopped, whoever has room left.
    pub stop_mb: Option<u64>,
    /// Both as submitted, to know the same request again.
    pub sent_need_mb: u64,
    pub sent_stop_mb: Option<u64>,
    /// What it takes while it is there.
    pub shares: Shares,
    /// The same as submitted, so without what was added for a GPU job that did
    /// not say.
    pub sent_shares: Shares,
    /// Jobs with the same word do the same work. Only to compare them.
    pub kind: Option<String>,
    /// Warn if it runs longer than this.
    pub remind_secs: Option<u64>,
    /// As submitted.
    pub level: Level,
    /// Set by hand later. Then this one counts, whatever the folder says.
    pub level_set: Option<Level>,
    pub can_stop: bool,
    pub uses_gpu: bool,
    pub state: State,
    pub reason: String,
    pub submitted_by: String,
    pub memory_stops: u32,
    pub interruptions: u32,
    pub start_failures: u32,
    /// Number of the latest run, 0 before the first.
    pub last_attempt: u32,
    /// The latest run has ended, but something that may be a part of it has
    /// not. It is named and warned about, and no other run starts before it is
    /// gone.
    pub left_behind: bool,
    /// Nothing shows that it has come out of this job, and that for so long that
    /// it does not keep its share of the GPU any more.
    pub let_go: bool,
    pub submitted_at: i64,
    pub queued_at: i64,
    pub updated_at: i64,
    pub line: Line,
}

/// Where a job stands in the queue. The times are by the clock that starts
/// with the machine, so after a restart the job waits anew.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Line {
    /// New with every submission and `retry`; bigger is later.
    pub number: i64,
    /// Its turn among the submitters, see `core::order::seats`.
    pub place: Option<i64>,
    pub since_ms: u64,
    /// How many that came later have started and use something that it lacked.
    pub passed_over: u32,
    /// Who they were: whoever is started twice counts once.
    pub passed_by: BTreeSet<JobId>,
    /// Since when memory has been kept free for it, and since when its shares.
    /// Once set, these stay until it has run.
    pub mem_kept_ms: Option<u64>,
    pub shares_kept_ms: Option<u64>,
}

impl Line {
    /// Nobody has to be passed over more often than this before something is
    /// done about it, so there is no need to remember more names.
    pub const MOST_NAMES: usize = 1_000;

    pub fn pass(&mut self, by: JobId) {
        if self.passed_by.contains(&by) {
            return;
        }
        if self.passed_by.len() < Self::MOST_NAMES {
            self.passed_by.insert(by);
        }
        self.passed_over += 1;
    }

    /// It has had its turn.
    pub fn served(&mut self) {
        self.passed_over = 0;
        self.passed_by.clear();
        (self.mem_kept_ms, self.shares_kept_ms) = (None, None);
    }
}

impl Job {
    /// May the program stop this job, or clean up after it, on its own?
    /// Jobs that use the GPU are left alone.
    pub fn auto_stoppable(&self) -> bool {
        self.can_stop && !self.uses_gpu
    }

    /// Whether it counts among those that are on the GPU at the same time.
    /// A job may take a share of it without computing there.
    pub fn takes_gpu(&self) -> bool {
        self.shares.contains_key(GPU)
    }
}
