//! The five places where the rules meet the real machine. The scheduler only
//! talks to these, so tests can replace each one.

use std::collections::HashMap;
use std::io;

use crate::core::advice::{Other, Span};
use crate::core::crashes::Crashes;
use crate::core::gpu::Book;
use crate::core::load::RunLoad;
use crate::core::model::{Attempt, Ending, Job, JobId, Level, Line, State};
use crate::core::reconcile::Paper;
use crate::core::shares::Shares;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Memory {
    pub total: u64,
    /// Free + purgeable + file-backed pages. Speculative pages are part of the
    /// file-backed ones and are not added again.
    pub available: u64,
    pub speculative: u64,
    pub wired: u64,
    pub swap_used: u64,
    pub decompressions: u64,
    pub swapins: u64,
    /// 1 normal, 2 warning, 4 critical.
    pub pressure: u64,
}

pub trait MemoryReader {
    fn read(&self) -> io::Result<Memory>;
}

/// What a supervisor has left on disk about one run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Papers {
    pub start: Paper<StartPaper>,
    pub refused: Option<String>,
    pub result: Paper<Ending>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StartPaper {
    pub supervisor: Ident,
    /// See `mac::proc::coalition`.
    #[serde(default)]
    pub coalition: Option<u64>,
    pub boot_id: String,
    pub started_at: i64,
}

/// One process, told apart from every other one since the machine started.
/// Process numbers are reused; `unique` is not.
#[derive(Clone, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct Ident {
    pub pid: i32,
    pub unique: u64,
}

/// How a supervisor that we started ourselves has exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reaped {
    pub job: JobId,
    pub n: u32,
    pub code: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StopOrder {
    pub grace_secs: u32,
    pub force: bool,
}

/// Why there is no supervisor.
#[derive(Debug)]
pub enum NoLaunch {
    /// Something is wrong with the folder of this job.
    Job(io::Error),
    /// Nobody can be started at the moment, whichever job it is.
    Anybody(io::Error),
}

pub trait Executor {
    /// Whether everything is there that a run needs. If nobody can tell, it is.
    fn is_complete(&self, job: JobId) -> bool;
    /// Make run `n` the current one and start its supervisor, which keeps the
    /// log below `log_max_mb`.
    fn launch(&mut self, job: JobId, n: u32, log_max_mb: u64) -> Result<i32, NoLaunch>;
    /// Do that in place of a supervisor that is gone.
    fn shorten_log(&mut self, job: JobId, n: u32, log_max_mb: u64) -> io::Result<()>;
    /// Change `current` so that no supervisor may start this job any more.
    fn withdraw(&mut self, job: JobId) -> io::Result<()>;
    /// Make `current` name run `n` again, for a run that turned out to be alive.
    fn restore(&mut self, job: JobId, n: u32) -> io::Result<()>;
    /// Leave a note that this job is to run once more although its last run has
    /// a result. The ledger knows that; this is for the day that it gets lost.
    fn note_retry(&mut self, _job: JobId) {}
    /// An error means that the files cannot be read right now.
    fn papers(&self, job: JobId, n: u32) -> io::Result<Papers>;
    /// Leave the terms of a stop where the supervisor will find them.
    fn write_stop(&mut self, job: JobId, n: u32, order: StopOrder) -> io::Result<()>;
    /// Collect supervisors that have exited, so none stays behind as a zombie.
    fn reap(&mut self) -> Vec<Reaped>;
    /// The environment may hold secrets; drop it once it is no longer needed.
    fn forget_environment(&mut self, job: JobId);
    /// On the disk where our files are, and where macOS keeps its swap.
    fn free_disk_mb(&self) -> io::Result<u64>;
}

/// Which processes of a run exist right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    pub lock_held: bool,
    pub supervisor: Option<Ident>,
    /// Processes of the run that we may stop.
    pub members: Vec<Ident>,
    /// Which of them was started by which other one.
    pub creators: HashMap<u64, u64>,
    /// Processes that may belong to the run but that we do not stop.
    pub left_alone: Vec<LeftAlone>,
    /// More of them, which may just as well belong to another job.
    pub strays: Vec<LeftAlone>,
}

impl Presence {
    pub fn is_empty(&self) -> bool {
        !self.lock_held
            && self.supervisor.is_none()
            && self.members.is_empty()
            && self.left_alone.is_empty()
            && self.strays.is_empty()
    }

    /// Something is there, but nothing shows that it has to do with this run.
    pub fn may_be_anybodys(&self) -> bool {
        !self.is_empty()
            && !self.lock_held
            && self.supervisor.is_none()
            && self.members.is_empty()
            && self.left_alone.is_empty()
            && self.strays.iter().all(|stray| stray.may_be_anybodys)
    }
}

/// A process that is not stopped, because it is not certain that it belongs to
/// the job, or because others may depend on it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LeftAlone {
    #[serde(flatten)]
    pub ident: Ident,
    pub name: String,
    pub why: String,
    /// Its creator, if that one is on the same list. Then a warning about the
    /// creator is enough.
    #[serde(skip)]
    pub came_with: Option<u64>,
    /// Nothing shows whether it has come out of this job or out of another one.
    #[serde(skip)]
    pub may_be_anybodys: bool,
}

/// How much memory the processes of a run take.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Those that belong to the run. At least this much: some may not have
    /// been readable.
    pub mb: u64,
    /// Those that may belong to it, by their unique ids. The same one may be
    /// on the lists of several runs.
    pub others: Vec<(u64, u64)>,
    pub complete: bool,
    /// The most that a single one of those that belong to it has ever used,
    /// also while nobody was looking.
    pub once_mb: u64,
}

pub trait Processes {
    /// Follow these runs from now on. To say whose something is, one has to know
    /// all runs that it may have come out of. So each is announced before it
    /// begins, and after a restart of the scheduler all that may still have
    /// something there, at once.
    fn follow(&mut self, runs: &[(JobId, u32)]);
    /// Look for the run in all three places: lock, list and marker.
    fn look(&mut self, job: JobId, n: u32, supervisor: Option<&Ident>) -> io::Result<Presence>;
    /// The same for a run that is over but has left something behind. As long
    /// as anybody is there, the list of the last second is good enough.
    fn remaining(&mut self, job: JobId, n: u32) -> io::Result<Presence>;
    fn name(&self, who: &Ident) -> String;
    /// Relies on the list of the last second. If it seems to be more than
    /// `closer_mb`, find out what the processes share.
    fn usage(&mut self, job: JobId, n: u32, closer_mb: u64) -> Usage;
    /// Signal one process, after checking that it is still the same one.
    fn signal(&mut self, job: JobId, n: u32, who: &Ident, signal: i32) -> io::Result<()>;
    /// The run is over; stop following it.
    fn forget(&mut self, job: JobId);
}

#[derive(Debug)]
pub enum StoreError {
    /// Nothing was saved, for example because the disk is full.
    CannotSave(String),
    /// The ledger was written by a newer version.
    TooNew(i64),
    /// The ledger cannot be trusted.
    Broken(String),
    /// There is none, or nothing is in it, although there are jobs.
    Lost,
    /// Only what it says about this one job makes no sense.
    Contradiction(String),
    /// It has not answered in time. What was to be saved may still be saved, or
    /// not. See [`Store::was_late`].
    Slow,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::CannotSave(why) => write!(f, "cannot save: {why}"),
            StoreError::TooNew(v) => write!(
                f,
                "the ledger has format {v}, which is newer than this program"
            ),
            StoreError::Broken(why) => write!(f, "the ledger is damaged: {why}"),
            StoreError::Lost => write!(f, "the ledger is gone although there are jobs"),
            StoreError::Contradiction(why) => write!(f, "{why}"),
            StoreError::Slow => write!(f, "the disk takes too long"),
        }
    }
}

impl std::error::Error for StoreError {}

#[derive(Clone, Debug)]
pub struct NewJob {
    pub request_id: String,
    pub command: Vec<String>,
    pub cwd: String,
    pub need_mb: u64,
    pub stop_mb: Option<u64>,
    pub remind_secs: Option<u64>,
    pub level: Level,
    pub can_stop: bool,
    pub uses_gpu: bool,
    /// What it takes, and what of that was said by whoever submits it.
    pub shares: Shares,
    pub sent_shares: Shares,
    pub kind: Option<String>,
    pub submitted_by: String,
    pub line: Line,
}

pub enum Submitted {
    New(Job),
    /// The same request had been accepted before.
    Known(Job),
}

/// A line for the append-only history.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub kind: &'static str,
    pub text: String,
}

/// One job together with its latest run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub job: Job,
    pub attempt: Option<Attempt>,
}

/// Something that somebody should know about, for as long as it lasts.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Alarm {
    pub kind: String,
    pub job: Option<JobId>,
    pub text: String,
    pub since: i64,
}

/// The ledger is not the original one any more.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rebuilt {
    pub at: i64,
    pub text: String,
}

/// Writes the files of a new job, whose number it is told. Called again if the
/// disk was full and room could be made.
pub type WriteFiles = Box<dyn FnMut(JobId) -> io::Result<()> + Send>;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Past {
    /// The most memory that each of them has used.
    pub peaks_mb: Vec<u64>,
    /// Another one has used at least this much, but was not seen all the time.
    pub at_least_mb: u64,
    /// When those were that ran with the present macOS, and what else the queue
    /// ran meanwhile.
    pub runs: Vec<(Span, Vec<Other>)>,
}

/// What is kept only to be shown. Nothing that decides about jobs reads it.
pub trait Records {
    /// What the machine was like during this run.
    fn save_load(&mut self, job: JobId, n: u32, load: &RunLoad) -> Result<(), StoreError>;
}

pub trait Store {
    fn ledger_id(&self) -> &str;
    /// Something was [`StoreError::Slow`], so nobody knows what is in the ledger
    /// now. Until it has been read again nothing can be saved.
    fn was_late(&self) -> bool {
        false
    }
    /// It has been read again.
    fn is_known_again(&mut self) {}
    /// How long to wait for an answer.
    fn set_patience(&mut self, _ms: u64) {}
    /// Nothing is left to look after, so wait that long, also for what was late
    /// before.
    fn no_hurry(&mut self, ms: u64) {
        self.set_patience(ms);
    }
    /// Remember which boot this is. Returns the previous boot and the last one
    /// that ended properly; the present one does not count as such any more. If the
    /// machine has restarted, everybody in line starts to wait anew, from
    /// `now_ms`. `open_book` may change the book on GPU jobs before all of it
    /// is saved at once, so that no crash is counted twice or not at all.
    fn open_boot(
        &mut self,
        boot_id: &str,
        now_ms: u64,
        now: i64,
        open_book: &mut dyn FnMut(&PreviousBoot, &mut Book),
    ) -> Result<(PreviousBoot, Book), StoreError>;
    fn record_clean_exit(&mut self, boot_id: &str, now: i64) -> Result<(), StoreError>;
    /// `write_files` runs after the number is known and before the job is
    /// saved, so an accepted job always has its files.
    fn submit(
        &mut self,
        new: &NewJob,
        now: i64,
        write_files: WriteFiles,
    ) -> Result<Submitted, StoreError>;
    fn by_request(&self, request_id: &str) -> Result<Option<Job>, StoreError>;
    /// Save a job, its latest run and one history line, all or nothing.
    fn save(&mut self, entry: &Entry, event: Option<&Event>, now: i64) -> Result<(), StoreError>;
    /// Save where these jobs stand in line, all or nothing.
    fn save_lines(&mut self, lines: &[(JobId, Line)]) -> Result<(), StoreError>;
    /// The last number in line and the last place that were given away.
    fn last_numbers(&self) -> Result<(i64, i64), StoreError>;
    fn save_book(&mut self, book: &Book, event: Option<&Event>, now: i64)
    -> Result<(), StoreError>;
    fn alarms(&self) -> Result<Vec<Alarm>, StoreError>;
    /// Replace the alarms, and add what has begun or ended to the history.
    fn save_alarms(
        &mut self,
        alarms: &[Alarm],
        events: &[(Option<JobId>, Event)],
        now: i64,
    ) -> Result<(), StoreError>;
    /// All jobs that somebody has to look after: those that are not finished,
    /// and those that have left something behind.
    fn unfinished(&self) -> Result<Vec<Entry>, StoreError>;
    fn entry(&self, id: JobId) -> Result<Option<Entry>, StoreError>;
    /// The latest finished jobs, the last to end first.
    fn finished(&self, state: Option<State>, limit: u32) -> Result<Vec<Entry>, StoreError>;
    /// How many jobs there are in each state.
    fn totals(&self) -> Result<Vec<(State, u64)>, StoreError>;
    /// All jobs that have ended and left nothing behind, the first to end
    /// first, and when.
    fn ended(&self) -> Result<Vec<(JobId, i64)>, StoreError>;
    /// Delete these jobs if they have ended, and the history of the machine
    /// from before that time.
    fn forget(&mut self, jobs: &[JobId], before: i64) -> Result<(), StoreError>;
    fn crashes(&self) -> Result<Crashes, StoreError>;
    fn save_crashes(&mut self, crashes: &Crashes) -> Result<(), StoreError>;
    /// When it had to be put together again from what was in the job folders,
    /// and how that went.
    fn rebuilt(&self) -> Result<Option<Rebuilt>, StoreError>;
    /// It has turned out to be damaged while it was in use.
    fn is_broken(&self) -> Option<String> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviousBoot {
    pub boot_id: Option<String>,
    /// The last one in which the scheduler has shut down properly.
    pub last_clean: Option<String>,
    /// So many jobs that take a share of the GPU were there when the machine
    /// restarted, or something of them.
    pub gpu_jobs: u32,
    /// What was written down about them makes no sense any more.
    pub book_lost: bool,
}

impl PreviousBoot {
    /// The scheduler had shut down properly before this start.
    pub fn clean_exit(&self) -> bool {
        self.boot_id.is_some() && self.boot_id == self.last_clean
    }
}

pub trait Clock {
    /// Milliseconds that never jump when the date is changed.
    fn elapsed_ms(&self) -> u64;
    /// The same without the time that the machine was asleep: for the time
    /// that a job is given to finish, since it cannot use the rest.
    fn awake_ms(&self) -> u64;
    /// Milliseconds since 1970, for records that people read.
    fn wall_ms(&self) -> i64;
}
