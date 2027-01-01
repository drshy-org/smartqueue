//! A whole machine in memory, for trying what cannot be tried on a real one
//! thousands of times: the scheduler dies between any two steps, supervisors
//! are killed, the disk fills up, the machine restarts. The supervisors move
//! on while the scheduler is thinking, as they do in reality.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

use super::{Pace, Parts, Refusal, Scheduler};
use crate::core::crashes::Crashes;
use crate::core::gpu::Book;
use crate::core::model::{Attempt, Ending, Job, JobId, Level, Line, Phase, State, StopWhy};
use crate::core::order::{Facts, RULES, Rule};
use crate::core::reconcile::Paper;
use crate::core::rules::Rules;
use crate::core::shares::Shares;
use crate::core::state;
use crate::files::exit;
use crate::ports::*;

#[path = "memory_tests.rs"]
mod memory_tests;

/// Thrown where the scheduler "dies". Not reported as a panic.
struct Died;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Born,
    Locked,
    Checked,
    Written,
    Prepared,
    Running,
    Saving,
    Leaving,
}

#[derive(Debug)]
struct Member {
    ident: Ident,
    main: bool,
    holds_lock: bool,
    stubborn: bool,
    /// The list of processes is only as fresh as the last look.
    noticed: bool,
    /// Has a terminal, for example, so it must never be signalled.
    spared: bool,
    /// Nobody can say for certain which job has started it. If it is spared
    /// as well, something shows that it was this one.
    stray: bool,
    mb: u64,
    /// It takes more and more until then.
    grows_to_mb: u64,
}

#[derive(Debug)]
struct Run {
    job: JobId,
    n: u32,
    supervisor: Option<(Ident, Stage)>,
    told: bool,
    /// By somebody who is not the scheduler.
    told_by_others: bool,
    /// The supervisor has passed the request on to the command.
    reached: bool,
    force: bool,
    members: Vec<Member>,
    start: Option<StartPaper>,
    refused: Option<String>,
    ending: Option<Ending>,
    result: Option<Ending>,
}

impl Run {
    /// The command runs, or its supervisor is past the point of no return.
    fn is_copy(&self) -> bool {
        !self.members.is_empty()
            || matches!(self.supervisor, Some((_, Stage::Prepared | Stage::Running)))
    }

    fn holds_lock(&self) -> bool {
        self.members.iter().any(|m| m.holds_lock)
            || self
                .supervisor
                .as_ref()
                .is_some_and(|(_, stage)| *stage != Stage::Born)
    }
}

/// What is to go wrong once, and at which moment, write or change of the
/// ledger exactly. Counted from 1.
#[derive(Clone, Debug, Default)]
struct Mishaps {
    /// The scheduler dies there.
    deaths: Vec<u64>,
    /// launchd starts it again without a pause, as it does with whoever has run
    /// for a while.
    is_back_at_once: bool,
    /// This write finds the disk full, and so do others for some seconds.
    full_disk: Option<u64>,
    /// The ledger does not take this change, but the next one.
    refusal: Option<u64>,
    /// It says too late that it has taken this one, or that it has not.
    delay: Option<(u64, bool)>,
}

impl Mishaps {
    fn is_none(&self) -> bool {
        self.deaths.is_empty()
            && self.full_disk.is_none()
            && self.refusal.is_none()
            && self.delay.is_none()
    }
}

/// How often there has been an opportunity for each of them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    moments: u64,
    writes: u64,
    changes: u64,
}

struct World {
    mishaps: Mishaps,
    counts: Counts,
    /// Until then the disk is full because of a mishap.
    full_until: u64,
    /// Nothing happens by chance: every command runs until it is told to end,
    /// and uses what `uses` says, or half of what it has asked for.
    scripted: bool,
    uses: BTreeMap<JobId, u64>,
    done: BTreeSet<JobId>,
    /// Jobs that do not end when they are asked to.
    deaf: BTreeSet<JobId>,
    total_mb: u64,
    /// The settings that the scheduler goes by.
    rules: Rules,
    /// The rules allow that GPU jobs are stopped to save memory.
    gpu_may_stop: bool,
    /// What macOS lets the GPU use, if the scheduler has been told. Then
    /// `None` means that macOS does not say.
    gpu_system_mb: Option<Option<u64>>,
    os_build: String,
    /// The version of macOS that the last scheduler has seen.
    last_os_build: String,
    /// What the whole machine has locked in memory.
    wired_mb: u64,
    seed: u64,
    random: u64,
    now: u64,
    boot: u32,
    unique: u64,
    faults: bool,
    may_die: bool,
    disk_full: bool,
    free_disk_mb: u64,
    /// What all other programs use.
    outside_mb: u64,
    /// `None`: it follows from what is available.
    pressure: Option<u64>,
    memory_unreadable: bool,
    pages_back: u64,
    read_at: u64,
    book: Book,
    crashes: Crashes,
    without_files: BTreeSet<JobId>,
    /// macOS has no room for another process, whoever asks.
    no_processes: bool,
    /// Until then no supervisor gets to do anything.
    held_up_until: u64,
    /// Supervisors do not wait for a lock that somebody else has.
    impatient: bool,
    /// The next supervisor of these ends before it has done anything.
    stillborn: BTreeSet<JobId>,
    /// When a supervisor was first told to stop.
    first_told_at: Option<u64>,
    /// Starting one of these is the end of the scheduler, at once or as soon
    /// as it looks at the memory again.
    fatal: BTreeSet<JobId>,
    fatal_later: bool,
    doomed: bool,
    /// Measuring one of these makes the program panic.
    unmeasurable: BTreeSet<JobId>,
    /// Looking for the processes of one of these takes so long.
    slow_looks: BTreeMap<JobId, u64>,
    /// Nothing can be written into the folders of these.
    locked_folders: BTreeSet<JobId>,
    /// Nor can anything in the folders of these be opened, not even the lock.
    closed_folders: BTreeSet<JobId>,
    /// The runs that this scheduler has said it knows.
    followed: BTreeSet<(JobId, u32)>,
    alarms: Vec<Alarm>,
    gpu_past: GpuPast,
    /// GPU jobs that ran when the machine went down, until somebody wants to
    /// have them run again.
    cut_off: BTreeSet<JobId>,
    /// Whoever says "go on" says as well that there was no crash.
    forgets: bool,
    /// Jobs that were told to stop although that could not be written down.
    emergencies: Vec<(JobId, u32)>,
    /// The files of the runs cannot be read, and that does not pass.
    unreadable: bool,
    /// So many signals do not get through, starting with the next one.
    lost_signals: u32,
    /// For each time the scheduler has cut the log of a run: could anybody
    /// still write to it?
    log_cuts: Vec<(JobId, u32, bool)>,
    /// Memory was short while these runs were there.
    was_short: BTreeSet<(JobId, u32)>,
    /// The most that each run has really used.
    peaks: BTreeMap<(JobId, u32), u64>,
    /// How long the ledger takes for anything, and until when it is busy.
    slow_save_ms: u64,
    late_until: Option<u64>,
    may_be_slow: bool,
    patience_ms: u64,
    runs: Vec<Run>,
    current: BTreeMap<JobId, u32>,
    reaped: Vec<Reaped>,
    ledger: BTreeMap<JobId, Entry>,
    clean_exit: Option<String>,
    last_boot: Option<String>,
    /// How often the command of a job was started since it was last retried.
    starts: BTreeMap<JobId, u32>,
    seen: Seen,
}

/// What a simulated life has contained, to prove that the interesting things
/// do happen in it.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    commands: u32,
    deaths: u32,
    reboots: u32,
    supervisors_killed: u32,
    refusals: u32,
    adopted: u32,
    still_running: u32,
    failed_saves: u32,
    slow: u32,
    swept: u32,
    faster_than_the_stop: u32,
    spared: u32,
    strays: u32,
    protected: u32,
    left_behind: u32,
    held_back: u32,
    memory_stops: u32,
    over_limit: u32,
    emergencies: u32,
    uses_more: u32,
    kept_free: u32,
    gpu_crashes: u32,
    alarms: u32,
    gpu_neighbours: u32,
    shared: u32,
    gpu_one_for_now: u32,
    gpu_memory_stops: u32,
    reloads: u32,
}

impl Seen {
    fn add(&mut self, more: Seen) {
        self.commands += more.commands;
        self.deaths += more.deaths;
        self.reboots += more.reboots;
        self.supervisors_killed += more.supervisors_killed;
        self.refusals += more.refusals;
        self.adopted += more.adopted;
        self.still_running += more.still_running;
        self.failed_saves += more.failed_saves;
        self.slow += more.slow;
        self.swept += more.swept;
        self.faster_than_the_stop += more.faster_than_the_stop;
        self.spared += more.spared;
        self.strays += more.strays;
        self.protected += more.protected;
        self.left_behind += more.left_behind;
        self.held_back += more.held_back;
        self.memory_stops += more.memory_stops;
        self.over_limit += more.over_limit;
        self.emergencies += more.emergencies;
        self.uses_more += more.uses_more;
        self.kept_free += more.kept_free;
        self.gpu_crashes += more.gpu_crashes;
        self.alarms += more.alarms;
        self.gpu_neighbours += more.gpu_neighbours;
        self.shared += more.shared;
        self.gpu_one_for_now += more.gpu_one_for_now;
        self.gpu_memory_stops += more.gpu_memory_stops;
        self.reloads += more.reloads;
    }
}

/// How many GPU jobs may run after the machine went down with some, worked out
/// a second time and without looking at how the scheduler does it. No life is
/// long enough to earn more than two.
#[derive(Debug, Default)]
struct GpuPast {
    /// When it went down, in seconds, since somebody has said "go on".
    crashes: Vec<i64>,
    last: Option<i64>,
    held: bool,
    /// It has not survived so many.
    too_many: Option<u32>,
}

impl GpuPast {
    fn went_down(&mut self, jobs: u32, now: i64, rules: &Rules) {
        self.crashes.retain(|at| now - at < 86_400);
        self.crashes.push(now);
        self.last = Some(now);
        self.held |= self.crashes.len() >= rules.gpu_crash_hold as usize;
        if jobs > 1 {
            self.too_many = Some(self.too_many.map_or(jobs, |n| n.min(jobs)));
        }
    }

    fn slots(&self, now: i64, rules: &Rules) -> u32 {
        if self.held {
            0
        } else if self.last.is_some_and(|at| now - at < 86_400) {
            1
        } else {
            let learned = self.too_many.map_or(4, |n| 4.min(n - 1));
            rules.gpu_slots.unwrap_or(learned)
        }
    }
}

/// The machine that is pretended. Jobs can have 8.5 GB of it.
const TOTAL_MB: u64 = 10_000;
/// The most that the use of one run changes in one step.
const STEP_MB: u64 = 400;

fn quick_rules() -> Rules {
    Rules {
        start_pause_secs: 5,
        settle_ms: 2_000,
        stuck_after_ms: 60_000,
        stuck_after_critical_ms: 5_000,
        calm_ms: 3_000,
        calm_second_ms: 10_000,
        after_signal_ms: 5_000,
        big_job_wait_ms: 10_000,
        shares: Shares::from([("gpu".into(), 100), ("license".into(), 3)]),
        ..Rules::for_machine(TOTAL_MB, 1_000_000)
    }
}

impl World {
    fn used_mb(&self) -> u64 {
        let members = self.runs.iter().flat_map(|r| &r.members);
        members.map(|m| m.mb).sum()
    }

    fn available_mb(&self) -> u64 {
        self.total_mb
            .saturating_sub(self.outside_mb + self.used_mb())
    }

    /// Nothing that could use anything is left of it, whether that has been
    /// written down or not.
    fn is_over(&self, job: JobId, n: u32) -> bool {
        let mut runs = self.runs.iter().filter(|r| r.job == job && r.n == n);
        runs.any(|run| {
            let done = run.ending.is_some() || run.start.is_some() && run.supervisor.is_none();
            done && run.members.iter().all(|m| m.spared || m.stray)
        })
    }

    /// Whether nothing of the last run of a job is left, whatever the ledger
    /// says.
    fn is_gone(&self, e: &Entry) -> bool {
        let n = e.attempt.as_ref().map_or(0, |a| a.n);
        let mut runs = self.runs.iter().filter(|r| r.job == e.job.id && r.n == n);
        let is_empty = runs.any(|r| r.members.is_empty());
        self.is_over(e.job.id, n) && is_empty
    }

    /// Whether the job ended a minute ago or longer, and all that is left may
    /// have come out of any other job just as well.
    fn has_let_go(&self, e: &Entry) -> bool {
        let Some(last) = e.attempt.as_ref().filter(|a| !a.is_active()) else {
            return false;
        };
        let mut runs = self.runs.iter();
        let run = runs.find(|r| r.job == e.job.id && r.n == last.n);
        let is_long_ago = |at| self.now as i64 - at >= 60_000;
        let may_be_anybodys = |m: &Member| m.stray && !m.spared && !m.holds_lock;
        last.ended_at.is_some_and(is_long_ago)
            && run.is_some_and(|r| r.supervisor.is_none() && r.members.iter().all(may_be_anybodys))
    }

    /// What has to be true whenever a run is handed to a supervisor, whatever
    /// the order and the settings are.
    fn check_admission(&mut self, job: JobId) {
        let seed = self.seed;
        let active = || {
            let running = self.ledger.values().filter_map(|e| {
                let run = e.attempt.as_ref().filter(|a| a.is_active())?;
                (!self.is_over(e.job.id, run.n)).then_some((&e.job, run))
            });
            running.filter(|(j, _)| j.id != job)
        };
        let new = &self.ledger[&job];
        let held: u64 = active().map(|(_, run)| run.held_mb).sum();
        // Whatever is used by somebody who is not counted with a running job.
        let is_active = |r: &&Run| active().any(|(j, run)| (j.id, run.n) == (r.job, r.n));
        let others = self.runs.iter().filter(|r| !is_active(r));
        let left_mb: u64 = others.flat_map(|r| &r.members).map(|m| m.mb).sum();
        let most_mb = self
            .rules
            .most_mb()
            .saturating_sub(self.outside_mb + left_mb);
        let ask = new.attempt.as_ref().expect("just begun").held_mb;
        // It may give up its margin if it would not even fit alone with it.
        let ask = if ask + STEP_MB <= most_mb {
            ask
        } else {
            state::least_mb(&new.job, None)
        };
        assert!(
            held + ask <= most_mb + STEP_MB,
            "seed {seed}: job {job} asks for {ask} MB, {held} MB are promised to others, and all can have {most_mb} MB"
        );
        let mut shared = 0;
        for (name, &wants) in &new.job.shares {
            // As long as anything is left of a run, it takes its shares. Once
            // its job is over, only that of the GPU, and not for longer than a
            // minute if nothing shows that it belongs to it.
            let there = self.ledger.values().filter(|e| {
                let is_active = e.attempt.as_ref().is_some_and(Attempt::is_active);
                let keeps_gpu = e.job.left_behind && !self.has_let_go(e);
                let is_left = is_active || name == "gpu" && keeps_gpu;
                e.job.id != job && is_left && !self.is_gone(e)
            });
            let there: Vec<u32> = there
                .filter_map(|e| e.job.shares.get(name).copied())
                .collect();
            let sum = wants + there.iter().sum::<u32>();
            let total = self.rules.shares[name];
            assert!(
                sum <= total,
                "seed {seed}: job {job} makes it {sum} of {total} {name}"
            );
            shared += u32::from(!there.is_empty());
        }
        if new.job.takes_gpu() {
            let slots = self.gpu_past.slots(self.now as i64 / 1_000, &self.rules);
            let (slots, limit_mb) = match self.gpu_system_mb {
                // It has to wait until macOS has answered.
                None => (0, 0),
                Some(None) => (slots.min(1), u64::MAX),
                Some(Some(system_mb)) => {
                    let share_mb = (system_mb * 8).div_ceil(10);
                    let fixed_mb = self.rules.gpu_mem_limit_mb;
                    (slots, fixed_mb.map_or(share_mb, |mb| mb.min(system_mb)))
                }
            };
            let others = active().filter(|(j, _)| j.takes_gpu()).count();
            assert!(
                others < slots as usize,
                "seed {seed}: GPU job {job} starts next to {others}, {slots} are allowed"
            );
            let on_gpu = || active().filter(|(j, _)| j.uses_gpu);
            let together_mb = ask + on_gpu().map(|(_, run)| run.held_mb).sum::<u64>();
            assert!(
                !new.job.uses_gpu || on_gpu().count() == 0 || together_mb <= limit_mb,
                "seed {seed}: with GPU job {job} they may use {together_mb} MB, and {limit_mb} MB are allowed"
            );
            self.seen.gpu_neighbours += u32::from(others > 0);
            self.seen.gpu_one_for_now += u32::from(slots == 1);
        }
        self.seen.shared += shared;
        self.seen.kept_free += u32::from(
            self.ledger
                .values()
                .any(|e| e.job.id != job && e.job.line.mem_kept_ms.is_some()),
        );
    }

    fn roll(&mut self, one_in: u64) -> bool {
        !self.scripted && self.pick(one_in) == 0
    }

    fn pick(&mut self, below: u64) -> u64 {
        if self.scripted {
            return 0;
        }
        self.random ^= self.random << 13;
        self.random ^= self.random >> 7;
        self.random ^= self.random << 17;
        (self.random >> 11) % below
    }

    fn boot_id(&self) -> String {
        format!("boot-{}", self.boot)
    }

    fn new_ident(&mut self) -> Ident {
        self.unique += 1;
        // Process numbers repeat all the time, unique ids never do.
        Ident {
            pid: 100 + (self.unique % 5) as i32,
            unique: self.unique,
        }
    }

    /// Called for each write, whoever writes.
    fn full(&mut self) -> io::Result<()> {
        self.counts.writes += 1;
        if self.mishaps.full_disk == Some(self.counts.writes) {
            self.full_until = self.now + 7_000;
        }
        if self.disk_full || self.now < self.full_until {
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        } else {
            Ok(())
        }
    }

    fn writable(&self, job: JobId) -> io::Result<()> {
        if self.locked_folders.contains(&job) || self.closed_folders.contains(&job) {
            Err(io::Error::from_raw_os_error(libc::EACCES))
        } else {
            Ok(())
        }
    }

    fn lock_held(&self, job: JobId) -> bool {
        self.runs.iter().any(|r| r.job == job && r.holds_lock())
    }

    fn step_everyone(&mut self) {
        if self.available_mb() < self.total_mb * 15 / 100 || self.pressure == Some(4) {
            self.was_short
                .extend(self.runs.iter().map(|r| (r.job, r.n)));
        }
        for i in 0..self.runs.len() {
            let job = self.runs[i].job;
            let uses_mb = self.uses.get(&job).copied();
            let mut left = STEP_MB;
            for member in &mut self.runs[i].members {
                let more = left.min(member.grows_to_mb.saturating_sub(member.mb));
                member.mb += more;
                left -= more;
                if self.scripted {
                    member.mb = uses_mb.unwrap_or(member.grows_to_mb);
                }
            }
            let run = &self.runs[i];
            let used_mb: u64 = run.members.iter().map(|m| m.mb).sum();
            let peak_mb = self.peaks.entry((run.job, run.n)).or_default();
            *peak_mb = used_mb.max(*peak_mb);
            if self.scripted || self.roll(2) {
                self.step(i);
            }
        }
    }

    /// One small step in the life of one run.
    fn step(&mut self, i: usize) {
        let (job, n) = (self.runs[i].job, self.runs[i].n);
        if self.runs[i]
            .supervisor
            .as_ref()
            .is_none_or(|(_, s)| matches!(s, Stage::Leaving))
        {
            // Children that nobody supervises come to an end on their own.
            let before = self.runs[i].members.len();
            if before > 0 && self.roll(30) {
                self.runs[i].members.pop();
            }
        }
        let Some((_, stage)) = self.runs[i].supervisor.clone() else {
            return;
        };
        let next = match stage {
            Stage::Born if self.now < self.held_up_until => Stage::Born,
            Stage::Born => {
                if self.lock_held(job) {
                    if self.impatient || self.roll(10) {
                        return self.refuse(i);
                    } else {
                        Stage::Born
                    }
                } else {
                    Stage::Locked
                }
            }
            Stage::Locked => {
                let withdrawn = self.current.get(&job) != Some(&n);
                if withdrawn || self.runs[i].start.is_some() || self.runs[i].told {
                    return self.refuse(i);
                }
                Stage::Checked
            }
            Stage::Checked => {
                if self.full().is_err() {
                    return self.leave(i, exit::DISK);
                }
                let supervisor = self.runs[i].supervisor.as_ref().unwrap().0.clone();
                let paper = StartPaper {
                    supervisor,
                    coalition: None,
                    boot_id: self.boot_id(),
                    started_at: 0,
                };
                self.runs[i].start = Some(paper);
                Stage::Written
            }
            Stage::Written => {
                // If the folder cannot be synced, the paper is taken back.
                if self.faults && self.roll(40) {
                    self.runs[i].start = None;
                    return self.leave(i, exit::DISK);
                }
                Stage::Prepared
            }
            Stage::Prepared if self.runs[i].told => {
                self.runs[i].ending = Some(Ending::StoppedBeforeStart);
                Stage::Saving
            }
            Stage::Prepared if self.faults && self.roll(40) => {
                self.runs[i].ending = Some(Ending::NoRoom {
                    why: "no room for another process".into(),
                });
                Stage::Saving
            }
            Stage::Prepared if self.roll(20) => {
                self.runs[i].ending = Some(Ending::NotStarted {
                    why: "no such file".into(),
                });
                Stage::Saving
            }
            Stage::Prepared => {
                self.start_command(i);
                Stage::Running
            }
            Stage::Running => {
                let told = self.runs[i].told;
                let main_alive = self.runs[i].members.iter().any(|m| m.main);
                if main_alive && told && !self.runs[i].reached {
                    // The command may end by itself just before the signal.
                    let others = self.runs[i].told_by_others;
                    if self.roll(4) {
                        self.runs[i].members.retain(|m| !m.main);
                        self.runs[i].ending = Some(Ending::Exited {
                            code: 0,
                            after_stop: others,
                        });
                        self.seen.faster_than_the_stop += u32::from(!others);
                    } else {
                        self.runs[i].reached = true;
                    }
                } else if main_alive && told {
                    let force = self.runs[i].force && self.roll(4);
                    // Even whoever ignores us is done at some point.
                    let done = self.roll(15);
                    self.runs[i].members.retain(|m| {
                        m.spared || m.stray || (m.stubborn && !force && !(m.main && done))
                    });
                    if !self.runs[i].members.iter().any(|m| m.main) {
                        let ending = if self.roll(3) {
                            Ending::Exited {
                                code: 0,
                                after_stop: true,
                            }
                        } else {
                            Ending::Signalled {
                                signal: 15,
                                after_stop: true,
                            }
                        };
                        self.runs[i].ending = Some(ending);
                    }
                } else if main_alive && (self.done.contains(&job) || self.roll(15)) {
                    self.runs[i].members.retain(|m| !m.main);
                    let code = if self.roll(3) { 1 } else { 0 };
                    self.runs[i].ending = Some(Ending::Exited {
                        code,
                        after_stop: false,
                    });
                } else if !main_alive {
                    // The scheduler has killed it.
                    self.runs[i].ending = Some(Ending::Signalled {
                        signal: libc::SIGKILL,
                        after_stop: told,
                    });
                }
                if self.runs[i].ending.is_some() {
                    Stage::Saving
                } else {
                    Stage::Running
                }
            }
            Stage::Saving => {
                if self.full().is_err() {
                    Stage::Saving
                } else {
                    self.runs[i].result = self.runs[i].ending.clone();
                    Stage::Leaving
                }
            }
            Stage::Leaving => return self.leave(i, exit::DONE),
        };
        if let Some((_, stage)) = &mut self.runs[i].supervisor {
            *stage = next;
        }
    }

    fn refuse(&mut self, i: usize) {
        self.seen.refusals += 1;
        if self.full().is_err() {
            return self.leave(i, exit::DISK);
        }
        self.runs[i].refused = Some("refused".into());
        self.leave(i, exit::REFUSED);
    }

    fn leave(&mut self, i: usize, code: i32) {
        self.runs[i].supervisor = None;
        self.reaped.push(Reaped {
            job: self.runs[i].job,
            n: self.runs[i].n,
            code: Some(code),
        });
    }

    /// The moment that everything is about.
    fn start_command(&mut self, i: usize) {
        let (job, n, seed) = (self.runs[i].job, self.runs[i].n, self.seed);
        let copies = self
            .runs
            .iter()
            .filter(|r| r.job == job && r.is_copy())
            .count();
        assert_eq!(
            copies, 1,
            "seed {seed}: job {job} runs {copies} times at once, latest run {n}"
        );
        let entry = &self.ledger[&job];
        let latest = entry.attempt.as_ref().expect("a run needs a record first");
        assert_eq!(
            latest.n, n,
            "seed {seed}: run {n} of job {job} started, the ledger is at {}",
            latest.n
        );
        assert!(
            matches!(latest.phase, Phase::Starting | Phase::Running),
            "seed {seed}: run {n} of job {job} started although the ledger says {:?}",
            latest.phase
        );
        for run in self.runs.iter().filter(|r| r.job == job) {
            let done = matches!(
                run.result,
                Some(Ending::Exited {
                    code: 0,
                    after_stop: false
                })
            );
            assert!(
                !done,
                "seed {seed}: job {job} was done after run {} and ran again",
                run.n
            );
        }
        let starts = self.starts.entry(job).or_default();
        *starts += 1;
        assert!(
            *starts == 1 || entry.job.can_stop,
            "seed {seed}: job {job} must not be repeated, and was started {starts} times"
        );
        assert!(
            !self.cut_off.contains(&job),
            "seed {seed}: GPU job {job} ran when the machine went down, and nobody wants it to run again"
        );
        let need_mb = entry.job.need_mb;
        self.seen.commands += 1;
        let holds_lock = !self.roll(4);
        // Most jobs are honest.
        let percent = if self.roll(4) {
            100 + self.pick(100)
        } else {
            50 + self.pick(50)
        };
        for child in 0..=self.pick(3) {
            let ident = self.new_ident();
            let stubborn = self.deaf.contains(&job) || self.roll(4);
            let spared = child > 0 && self.roll(8);
            let stray = child > 0 && !spared && self.roll(8);
            self.runs[i].members.push(Member {
                ident,
                main: child == 0,
                holds_lock: holds_lock && !stray,
                stubborn,
                noticed: false,
                spared,
                stray,
                mb: 0,
                grows_to_mb: if child == 0 {
                    need_mb * percent / 100
                } else {
                    30
                },
            });
        }
    }

    /// So many GPU jobs were there, as far as the ledger says.
    fn lost_gpu_jobs(&self) -> u32 {
        let on_gpu = self.ledger.values().filter(|e| e.job.takes_gpu());
        let there = on_gpu.filter(|e| {
            e.job.left_behind && !e.job.let_go || e.attempt.as_ref().is_some_and(Attempt::is_active)
        });
        there.count() as u32
    }

    fn reboot(&mut self) {
        self.seen.reboots += 1;
        let boot = self.boot_id();
        if self.clean_exit.as_ref() != Some(&boot) {
            let on_gpu = self.ledger.values().filter(|e| e.job.uses_gpu);
            let cut_off = on_gpu.filter_map(|e| {
                let run = e.attempt.as_ref().filter(|a| a.is_active())?;
                let was_there = |r: &Run| {
                    (r.job, r.n) == (e.job.id, run.n) && r.start.is_some() && r.result.is_none()
                };
                let counts = run.boot_id == boot && run.stop.is_none();
                (counts && self.runs.iter().any(was_there)).then_some(e.job.id)
            });
            self.cut_off.extend(cut_off);
        }
        self.pages_back = 0;
        self.boot += 1;
        self.reaped.clear();
        for run in &mut self.runs {
            run.supervisor = None;
            run.members.clear();
        }
    }

    fn kill_a_supervisor(&mut self) {
        let alive: Vec<usize> = (0..self.runs.len())
            .filter(|&i| self.runs[i].supervisor.is_some())
            .collect();
        if !alive.is_empty() {
            let i = alive[self.pick(alive.len() as u64) as usize];
            self.runs[i].supervisor = None;
            self.reaped.push(Reaped {
                job: self.runs[i].job,
                n: self.runs[i].n,
                code: None,
            });
            self.seen.supervisors_killed += 1;
        }
    }

    fn run(&mut self, job: JobId, n: u32) -> Option<&mut Run> {
        self.runs.iter_mut().find(|r| r.job == job && r.n == n)
    }
}

#[derive(Clone)]
struct Machine(Rc<RefCell<World>>);

impl Machine {
    /// Everything the scheduler does to the world goes through here. The world
    /// moves on before and after, and the scheduler may die before and after.
    fn act<T>(&self, what: impl FnOnce(&mut World) -> T) -> T {
        self.moment();
        let result = what(&mut self.0.borrow_mut());
        self.moment();
        result
    }

    /// Like `act`, for the ledger, which may take its time. Then whoever asks
    /// hears nothing, and what was to be saved is saved later, or never.
    fn read<T>(
        &self,
        what: impl FnOnce(&mut World) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        self.act(|w| {
            let wait_ms = w.patience_ms;
            if w.late_until.is_some_and(|end| w.now < end) {
                return Err(StoreError::Slow);
            }
            let mut takes_ms = w.slow_save_ms;
            if w.faults && w.may_be_slow && w.roll(400) {
                takes_ms = w.pick(20_000);
            }
            if takes_ms <= wait_ms {
                w.now += takes_ms;
                return what(w);
            }
            w.late_until = Some(w.now + takes_ms);
            w.now += wait_ms;
            w.seen.slow += 1;
            if w.scripted || !w.roll(3) {
                let _ = what(w);
            }
            Err(StoreError::Slow)
        })
    }

    fn write<T>(
        &self,
        what: impl FnOnce(&mut World) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        if self.was_late() {
            return Err(StoreError::Slow);
        }
        let (refused, late) = {
            let mut w = self.0.borrow_mut();
            w.counts.changes += 1;
            let (now, plan) = (w.counts.changes, &w.mishaps);
            let late = plan.delay.filter(|(at, _)| *at == now);
            (plan.refusal == Some(now), late)
        };
        let refusal = |_: &mut World| Err(StoreError::CannotSave("refused".into()));
        if refused {
            return self.act(refusal);
        }
        let Some((_, is_taken)) = late else {
            return self.read(what);
        };
        let usual_ms = std::mem::replace(&mut self.0.borrow_mut().slow_save_ms, 3_000);
        let result = if is_taken {
            self.read(what)
        } else {
            self.read(refusal)
        };
        self.0.borrow_mut().slow_save_ms = usual_ms;
        result
    }

    fn moment(&self) {
        let mut world = self.0.borrow_mut();
        world.counts.moments += 1;
        world.now += world.pick(3);
        if world.scripted || world.roll(2) {
            world.step_everyone();
        }
        let is_due = world.mishaps.deaths.contains(&world.counts.moments);
        if is_due || world.faults && world.may_die && world.roll(150) {
            world.seen.deaths += 1;
            drop(world);
            resume_unwind(Box::new(Died));
        }
    }
}

impl Executor for Machine {
    fn is_complete(&self, job: JobId) -> bool {
        self.act(|w| !w.without_files.contains(&job))
    }

    fn shorten_log(&mut self, job: JobId, n: u32, _: u64) -> io::Result<()> {
        let mut w = self.0.borrow_mut();
        let mut runs = w.runs.iter().filter(|r| r.job == job && r.n == n);
        let in_use = runs.any(|r| r.supervisor.is_some() || !r.members.is_empty());
        w.log_cuts.push((job, n, in_use));
        Ok(())
    }

    fn launch(&mut self, job: JobId, n: u32, _: u64) -> Result<i32, NoLaunch> {
        if self.0.borrow().total_mb == TOTAL_MB {
            self.0.borrow_mut().check_admission(job);
        }
        self.act(|w| w.writable(job)).map_err(NoLaunch::Job)?;
        self.act(|w| w.full().map(|()| w.current.insert(job, n)))
            .map_err(NoLaunch::Anybody)?;
        if self.0.borrow().fatal.contains(&job) {
            if self.0.borrow().fatal_later {
                self.0.borrow_mut().doomed = true;
                return Ok(0);
            }
            resume_unwind(Box::new(Died));
        }
        self.act(|w| {
            if w.no_processes || w.faults && w.roll(30) {
                return Err(NoLaunch::Anybody(io::Error::from_raw_os_error(
                    libc::EAGAIN,
                )));
            }
            let seed = w.seed;
            assert!(w.followed.contains(&(job, n)), "seed {seed}: {job} {n}");
            let ident = w.new_ident();
            let pid = ident.pid;
            let stillborn = w.stillborn.remove(&job);
            if stillborn {
                w.reaped.push(Reaped { job, n, code: None });
            }
            w.runs.push(Run {
                job,
                n,
                supervisor: (!stillborn).then_some((ident, Stage::Born)),
                told: false,
                told_by_others: false,
                reached: false,
                force: false,
                members: Vec::new(),
                start: None,
                refused: None,
                ending: None,
                result: None,
            });
            Ok(pid)
        })
    }

    fn withdraw(&mut self, job: JobId) -> io::Result<()> {
        self.act(|w| {
            w.full()?;
            w.writable(job)?;
            w.current.insert(job, 0);
            Ok(())
        })
    }

    fn restore(&mut self, job: JobId, n: u32) -> io::Result<()> {
        self.act(|w| {
            w.full()?;
            w.seen.adopted += 1;
            w.current.insert(job, n);
            Ok(())
        })
    }

    fn papers(&self, job: JobId, n: u32) -> io::Result<Papers> {
        self.act(|w| {
            if w.closed_folders.contains(&job) {
                return Err(io::Error::from_raw_os_error(libc::EACCES));
            }
            if w.unreadable || w.faults && w.roll(40) {
                return Err(io::Error::from_raw_os_error(libc::ENFILE));
            }
            Ok(match w.run(job, n) {
                Some(run) => Papers {
                    start: run.start.clone().map_or(Paper::Missing, Paper::Read),
                    refused: run.refused.clone(),
                    result: run.result.clone().map_or(Paper::Missing, Paper::Read),
                },
                None => Papers {
                    start: Paper::Missing,
                    refused: None,
                    result: Paper::Missing,
                },
            })
        })
    }

    fn write_stop(&mut self, job: JobId, n: u32, order: StopOrder) -> io::Result<()> {
        self.act(|w| {
            w.full()?;
            if let Some(run) = w.run(job, n) {
                run.force = order.force;
            }
            Ok(())
        })
    }

    fn reap(&mut self) -> Vec<Reaped> {
        self.act(|w| std::mem::take(&mut w.reaped))
    }

    fn forget_environment(&mut self, _: JobId) {}

    fn free_disk_mb(&self) -> io::Result<u64> {
        Ok(self.0.borrow().free_disk_mb)
    }
}

impl MemoryReader for Machine {
    fn read(&self) -> io::Result<Memory> {
        if std::mem::take(&mut self.0.borrow_mut().doomed) {
            resume_unwind(Box::new(Died));
        }
        self.act(|w| {
            if w.memory_unreadable || w.faults && w.roll(200) {
                return Err(io::Error::from_raw_os_error(libc::EPERM));
            }
            let available_mb = w.available_mb();
            let tight = available_mb < 700;
            let passed = w.now - w.read_at;
            w.read_at = w.now;
            w.pages_back += passed * if tight { 100 } else { 1 };
            let pressure = w.pressure.unwrap_or(match available_mb {
                0..150 => 4,
                150..700 => 2,
                _ => 1,
            });
            Ok(Memory {
                total: w.total_mb << 20,
                available: available_mb << 20,
                wired: w.wired_mb << 20,
                pressure,
                decompressions: w.pages_back,
                ..Memory::default()
            })
        })
    }
}

impl Processes for Machine {
    fn follow(&mut self, runs: &[(JobId, u32)]) {
        self.0.borrow_mut().followed.extend(runs);
    }

    fn look(&mut self, job: JobId, n: u32, supervisor: Option<&Ident>) -> io::Result<Presence> {
        self.act(|w| {
            w.followed.insert((job, n));
            if w.faults && w.roll(40) {
                return Err(io::Error::from_raw_os_error(libc::EPERM));
            }
            if w.closed_folders.contains(&job) {
                return Err(io::Error::from_raw_os_error(libc::EACCES));
            }
            w.now += w.slow_looks.get(&job).copied().unwrap_or(0);
            // One thing after the other, while the world goes on.
            let lock_held = w.lock_held(job);
            w.step_everyone();
            let alive = w
                .run(job, n)
                .and_then(|r| r.supervisor.as_ref().map(|(ident, _)| ident.clone()))
                .filter(|ident| {
                    // Or it says so itself, in its first file.
                    Some(ident) == supervisor
                        || supervisor.is_none() && w.run(job, n).is_some_and(|r| r.start.is_some())
                });
            w.step_everyone();
            // With a supervisor in charge nobody searches the whole machine.
            let search = !lock_held || alive.is_none();
            let fresh = search || w.scripted || w.roll(3);
            let mut presence = Presence {
                lock_held,
                supervisor: alive,
                ..Presence::default()
            };
            if let Some(run) = w.run(job, n) {
                for member in &mut run.members {
                    member.noticed |= fresh;
                    let left_alone = LeftAlone {
                        ident: member.ident.clone(),
                        name: "x".into(),
                        why: "x".into(),
                        came_with: None,
                        may_be_anybodys: member.stray && !member.spared,
                    };
                    if !member.noticed {
                    } else if member.stray {
                        presence.strays.push(left_alone);
                    } else if member.spared {
                        presence.left_alone.push(left_alone);
                    } else {
                        presence.members.push(member.ident.clone());
                    }
                }
            }
            w.seen.strays += u32::from(!presence.strays.is_empty() && search);
            w.seen.spared += u32::from(!presence.left_alone.is_empty() && search);
            Ok(presence)
        })
    }

    fn remaining(&mut self, job: JobId, n: u32) -> io::Result<Presence> {
        {
            // Or something could seem to be from another one alone.
            let w = self.0.borrow();
            let seed = w.seed;
            assert!(w.followed.contains(&(job, n)), "seed {seed}: {job} {n}");
        }
        self.look(job, n, None)
    }

    fn name(&self, _: &Ident) -> String {
        "x".into()
    }

    fn usage(&mut self, job: JobId, n: u32, _: u64) -> Usage {
        let odd = self.0.borrow().unmeasurable.contains(&job);
        assert!(!odd, "a fault while job {job} is measured");
        self.act(|w| {
            let mut usage = Usage {
                complete: true,
                ..Usage::default()
            };
            let run = w.run(job, n);
            for member in run.iter().flat_map(|r| &r.members) {
                if !member.noticed {
                } else if member.spared || member.stray {
                    usage.others.push((member.ident.unique, member.mb));
                } else {
                    usage.mb += member.mb;
                }
            }
            usage
        })
    }

    fn signal(&mut self, job: JobId, n: u32, who: &Ident, signal: i32) -> io::Result<()> {
        self.act(|w| {
            if w.lost_signals > 0 {
                w.lost_signals -= 1;
                return Err(io::Error::from_raw_os_error(libc::EPERM));
            }
            let seed = w.seed;
            let entry = w.ledger[&job].clone();
            let attempt = entry.attempt.expect("nothing to signal without a run");
            assert_eq!(attempt.n, n, "seed {seed}");
            let emergency = w.emergencies.contains(&(job, n));
            let run = w.run(job, n).expect("signalled a run that never was");
            if attempt.stop.is_none() && !emergency {
                assert!(
                    entry.job.auto_stoppable() && run.result.is_some(),
                    "seed {seed}: signalled job {job} without a recorded reason"
                );
                w.seen.swept += 1;
            }
            w.first_told_at.get_or_insert(w.now);
            let run = w.run(job, n).expect("still there");
            if let Some((ident, _)) = &run.supervisor
                && ident == who
            {
                assert_eq!(
                    signal,
                    libc::SIGTERM,
                    "seed {seed}: never kill a supervisor"
                );
                run.told = true;
            } else {
                assert!(
                    !run.members
                        .iter()
                        .any(|m| m.ident == *who && (m.spared || m.stray)),
                    "seed {seed}: signalled somebody who is left alone"
                );
                run.members
                    .retain(|m| m.ident != *who || (signal != libc::SIGKILL && m.stubborn));
            }
            Ok(())
        })
    }

    fn forget(&mut self, job: JobId) {
        self.0.borrow_mut().followed.retain(|(id, _)| *id != job);
    }
}

impl Store for Machine {
    fn ledger_id(&self) -> &str {
        "ledger"
    }

    fn was_late(&self) -> bool {
        self.0.borrow().late_until.is_some()
    }

    fn set_patience(&mut self, ms: u64) {
        self.0.borrow_mut().patience_ms = ms;
    }

    fn is_known_again(&mut self) {
        let mut w = self.0.borrow_mut();
        let now = w.now;
        w.late_until.take_if(|end| *end <= now);
    }

    fn open_boot(
        &mut self,
        boot_id: &str,
        now_ms: u64,
        now: i64,
        open_book: &mut dyn FnMut(&PreviousBoot, &mut Book),
    ) -> Result<(PreviousBoot, Book), StoreError> {
        self.write(|w| {
            // The daemon has found out before that there is room.
            if w.now < w.full_until {
                return Err(StoreError::CannotSave("no room".into()));
            }
            let restarted = w.last_boot.as_ref().is_some_and(|b| b != boot_id);
            let last_clean = w.clean_exit.clone();
            w.clean_exit.take_if(|b| b == boot_id);
            let previous = PreviousBoot {
                last_clean,
                boot_id: w.last_boot.replace(boot_id.to_owned()),
                gpu_jobs: if restarted { w.lost_gpu_jobs() } else { 0 },
                book_lost: false,
            };
            if previous.gpu_jobs > 0 && !previous.clean_exit() {
                w.gpu_past
                    .went_down(previous.gpu_jobs, now / 1_000, &w.rules);
                w.seen.gpu_crashes += 1;
            }
            if w.last_os_build != w.os_build {
                // What this one survives, nobody knows yet.
                w.gpu_past.too_many = None;
                w.last_os_build.clone_from(&w.os_build);
            }
            open_book(&previous, &mut w.book);
            for entry in w.ledger.values_mut() {
                if restarted && entry.job.state.is_waiting() {
                    let line = &mut entry.job.line;
                    line.since_ms = now_ms;
                    (line.mem_kept_ms, line.shares_kept_ms) = (None, None);
                }
            }
            Ok((previous, w.book.clone()))
        })
    }

    fn record_clean_exit(&mut self, boot_id: &str, _: i64) -> Result<(), StoreError> {
        self.write(|w| {
            w.full()
                .map_err(|e| StoreError::CannotSave(e.to_string()))?;
            w.clean_exit = Some(boot_id.to_owned());
            Ok(())
        })
    }

    fn submit(
        &mut self,
        new: &NewJob,
        now: i64,
        mut write_files: WriteFiles,
    ) -> Result<Submitted, StoreError> {
        self.write(|w| {
            w.full()
                .map_err(|e| StoreError::CannotSave(e.to_string()))?;
            let id = w.ledger.len() as JobId + 1;
            write_files(id).map_err(|e| StoreError::CannotSave(e.to_string()))?;
            let job = Job {
                id,
                request_id: new.request_id.clone(),
                command: new.command.clone(),
                cwd: new.cwd.clone(),
                need_mb: new.need_mb,
                ask_mb: new.need_mb,
                stop_mb: new.stop_mb,
                sent_need_mb: new.need_mb,
                sent_stop_mb: new.stop_mb,
                remind_secs: new.remind_secs,
                level: new.level,
                level_set: None,
                can_stop: new.can_stop,
                uses_gpu: new.uses_gpu,
                shares: new.shares.clone(),
                sent_shares: new.sent_shares.clone(),
                kind: new.kind.clone(),
                state: State::Queued,
                reason: String::new(),
                submitted_by: new.submitted_by.clone(),
                memory_stops: 0,
                interruptions: 0,
                start_failures: 0,
                last_attempt: 0,
                left_behind: false,
                let_go: false,
                submitted_at: now,
                queued_at: now,
                updated_at: now,
                line: new.line.clone(),
            };
            w.ledger.insert(
                id,
                Entry {
                    job: job.clone(),
                    attempt: None,
                },
            );
            Ok(Submitted::New(job))
        })
    }

    fn by_request(&self, request_id: &str) -> Result<Option<Job>, StoreError> {
        self.read(|w| {
            let mut jobs = w.ledger.values().map(|e| &e.job);
            Ok(jobs.find(|j| j.request_id == request_id).cloned())
        })
    }

    fn save_lines(&mut self, lines: &[(JobId, Line)]) -> Result<(), StoreError> {
        self.write(|w| {
            w.full()
                .map_err(|e| StoreError::CannotSave(e.to_string()))?;
            for (job, line) in lines {
                w.ledger.get_mut(job).expect("a known job").job.line = line.clone();
            }
            Ok(())
        })
    }

    fn last_numbers(&self) -> Result<(i64, i64), StoreError> {
        self.read(|w| {
            let lines = || w.ledger.values().map(|e| &e.job.line);
            Ok((
                lines().map(|l| l.number).max().unwrap_or(0),
                lines().filter_map(|l| l.place).max().unwrap_or(0),
            ))
        })
    }

    fn save_book(&mut self, book: &Book, event: Option<&Event>, _: i64) -> Result<(), StoreError> {
        self.write(|w| {
            w.full()
                .map_err(|e| StoreError::CannotSave(e.to_string()))?;
            w.book = book.clone();
            // It counts from here on, even if nobody lives to tell.
            if event.is_some_and(|e| e.kind == "gpu_resume") {
                if w.forgets {
                    w.gpu_past = GpuPast::default();
                }
                (w.gpu_past.held, w.gpu_past.crashes) = (false, Vec::new());
            }
            Ok(())
        })
    }

    fn alarms(&self) -> Result<Vec<Alarm>, StoreError> {
        self.read(|w| Ok(w.alarms.clone()))
    }

    fn save_alarms(
        &mut self,
        alarms: &[Alarm],
        events: &[(Option<JobId>, Event)],
        _: i64,
    ) -> Result<(), StoreError> {
        self.write(|w| {
            w.full()
                .map_err(|e| StoreError::CannotSave(e.to_string()))?;
            w.alarms = alarms.to_vec();
            w.seen.alarms += events.len() as u32;
            Ok(())
        })
    }

    fn save(&mut self, entry: &Entry, event: Option<&Event>, _: i64) -> Result<(), StoreError> {
        let saved = self.write(|w| {
            let room = w.full();
            let stop = entry.attempt.as_ref().and_then(|a| a.stop.as_ref());
            let is_stop = event.is_some_and(|e| e.kind == "stopping");
            if let Some(stop) = stop.filter(|_| is_stop) {
                let job = &entry.job;
                let n = entry.attempt.as_ref().expect("has a stop").n;
                // Afterwards the settings may be other ones.
                let before = w.ledger[&job.id].attempt.as_ref();
                let is_new = before.is_none_or(|a| a.n != n || a.stop.is_none())
                    && !w.emergencies.contains(&(job.id, n));
                if room.is_err() && stop.why != StopWhy::Cancel {
                    w.emergencies.push((job.id, n));
                    w.seen.emergencies += 1;
                }
                match stop.why {
                    StopWhy::Memory => {
                        let may = job.auto_stoppable()
                            || job.can_stop && !stop.force && (w.gpu_may_stop || !is_new);
                        assert!(may, "seed {}: {job:?}", w.seed);
                        w.seen.memory_stops += 1;
                        w.seen.gpu_memory_stops += u32::from(job.uses_gpu && is_new);
                    }
                    StopWhy::OverLimit => {
                        // It is only killed if it does not listen and memory
                        // runs out.
                        let insists = w.was_short.contains(&(job.id, n)) && !job.uses_gpu;
                        let is_over = job.stop_mb.is_some_and(|mb| w.peaks[&(job.id, n)] > mb);
                        let may = is_over && job.can_stop && (!stop.force || insists);
                        assert!(may, "seed {}: {job:?}", w.seed);
                        w.seen.over_limit += 1;
                    }
                    StopWhy::Cancel => {}
                    StopWhy::Forgotten => panic!("only in a ledger that was put together again"),
                }
            }
            w.seen.uses_more += u32::from(event.is_some_and(|e| e.kind == "uses_more"));
            if let Err(error) = room {
                w.seen.failed_saves += 1;
                return Err(StoreError::CannotSave(error.to_string()));
            }
            let active = |a: &Attempt| matches!(a.phase, Phase::Starting | Phase::Running);
            if let Some(old) = w.ledger[&entry.job.id]
                .attempt
                .as_ref()
                .filter(|a| active(a))
            {
                let new = entry.attempt.as_ref().expect("a run is never forgotten");
                assert_eq!(
                    new.n, old.n,
                    "seed {}: a second run while the first is active",
                    w.seed
                );
            }
            w.ledger.insert(entry.job.id, entry.clone());
            if event.is_some_and(|e| e.kind == "retry") {
                w.cut_off.remove(&entry.job.id);
            }
            if entry.job.left_behind {
                w.seen.left_behind += 1;
                if entry.job.state.is_waiting() {
                    w.seen.held_back += 1;
                }
            }
            Ok(())
        });
        let attempt = entry.attempt.as_ref();
        if let (Err(StoreError::Slow | StoreError::CannotSave(_)), Some(run)) = (&saved, attempt)
            && run.stop.as_ref().is_some_and(|s| s.why != StopWhy::Cancel)
        {
            // It may be told all the same, and nobody has written it down.
            self.0.borrow_mut().emergencies.push((entry.job.id, run.n));
        }
        saved
    }

    fn unfinished(&self) -> Result<Vec<Entry>, StoreError> {
        self.read(|w| {
            Ok(w.ledger
                .values()
                .filter(|e| !e.job.state.is_finished() || e.job.left_behind)
                .cloned()
                .collect())
        })
    }

    fn entry(&self, id: JobId) -> Result<Option<Entry>, StoreError> {
        self.read(|w| Ok(w.ledger.get(&id).cloned()))
    }

    fn finished(&self, _: Option<State>, _: u32) -> Result<Vec<Entry>, StoreError> {
        self.read(|w| {
            let finished = w.ledger.values().filter(|e| e.job.state.is_finished());
            Ok(finished.cloned().collect())
        })
    }

    fn totals(&self) -> Result<Vec<(State, u64)>, StoreError> {
        Ok(Vec::new())
    }

    fn ended(&self) -> Result<Vec<(JobId, i64)>, StoreError> {
        self.read(|w| {
            let jobs = w.ledger.values().map(|e| &e.job);
            let ended = jobs.filter(|j| j.state.is_finished() && !j.left_behind);
            let mut ended: Vec<_> = ended.map(|j| (j.id, j.updated_at)).collect();
            ended.sort_by_key(|&(id, at)| (at, id));
            Ok(ended)
        })
    }

    fn forget(&mut self, jobs: &[JobId], _: i64) -> Result<(), StoreError> {
        self.write(|w| {
            w.ledger
                .retain(|id, e| !jobs.contains(id) || !e.job.state.is_finished());
            Ok(())
        })
    }

    fn crashes(&self) -> Result<Crashes, StoreError> {
        self.read(|w| Ok(w.crashes.clone()))
    }

    fn save_crashes(&mut self, crashes: &Crashes) -> Result<(), StoreError> {
        self.write(|w| {
            w.full()
                .map_err(|e| StoreError::CannotSave(e.to_string()))?;
            w.crashes = crashes.clone();
            Ok(())
        })
    }

    fn rebuilt(&self) -> Result<Option<Rebuilt>, StoreError> {
        Ok(None)
    }
}

impl Clock for Machine {
    fn elapsed_ms(&self) -> u64 {
        self.0.borrow().now
    }

    fn awake_ms(&self) -> u64 {
        self.0.borrow().now
    }

    fn wall_ms(&self) -> i64 {
        self.0.borrow().now as i64
    }
}

type Sched = Scheduler<Machine, Machine, Machine, Machine, Machine>;

/// Run a piece of the scheduler's life. `None`: it died on the way.
fn alive<T>(work: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(work)) {
        Ok(value) => Some(value),
        Err(cause) if cause.is::<Died>() => None,
        Err(cause) => resume_unwind(cause),
    }
}

struct Life {
    machine: Machine,
    rules: Rules,
    sched: Option<Sched>,
    /// Everything around the scheduler changes as well: the settings, macOS,
    /// and whether anybody is there at all.
    wild: bool,
}

thread_local! {
    static DICE: Cell<u64> = const { Cell::new(1) };
}

/// The worst order that anybody could write: other numbers in every round.
fn by_dice(_: &Facts) -> i64 {
    DICE.with(|dice| {
        let mut random = dice.get();
        random ^= random << 13;
        random ^= random >> 7;
        random ^= random << 17;
        dice.set(random);
        random as i64
    })
}

/// Sometimes fewer than before, and sometimes less than some jobs want.
fn some_totals(w: &mut World) -> Shares {
    let gpu = [100, 100, 100, 60, 250][w.pick(5) as usize];
    let license = 1 + w.pick(3) as u32;
    Shares::from([("gpu".into(), gpu), ("license".into(), license)])
}

fn some_shares(w: &mut World) -> Shares {
    let mut shares = Shares::new();
    if w.roll(3) {
        shares.insert("gpu".into(), 10 + 10 * w.pick(9) as u32);
    }
    if w.roll(3) {
        shares.insert("license".into(), 1 + w.pick(3) as u32);
    }
    shares
}

const BY_DICE: (&str, Rule) = ("dice", by_dice);

impl Life {
    fn new(seed: u64) -> Self {
        let world = World {
            mishaps: Mishaps::default(),
            counts: Counts::default(),
            full_until: 0,
            scripted: false,
            uses: BTreeMap::new(),
            done: BTreeSet::new(),
            deaf: BTreeSet::new(),
            total_mb: TOTAL_MB,
            rules: quick_rules(),
            gpu_may_stop: false,
            gpu_system_mb: Some(Some(TOTAL_MB)),
            os_build: "build".into(),
            last_os_build: "build".into(),
            wired_mb: 0,
            seed,
            random: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            now: 1_000,
            boot: 1,
            unique: 0,
            faults: true,
            may_die: true,
            disk_full: false,
            free_disk_mb: 500_000,
            outside_mb: 0,
            pressure: None,
            memory_unreadable: false,
            pages_back: 0,
            read_at: 0,
            book: Book::default(),
            crashes: Crashes::default(),
            without_files: BTreeSet::new(),
            no_processes: false,
            held_up_until: 0,
            impatient: false,
            stillborn: BTreeSet::new(),
            first_told_at: None,
            fatal: BTreeSet::new(),
            fatal_later: false,
            doomed: false,
            unmeasurable: BTreeSet::new(),
            slow_looks: BTreeMap::new(),
            locked_folders: BTreeSet::new(),
            closed_folders: BTreeSet::new(),
            followed: BTreeSet::new(),
            alarms: Vec::new(),
            gpu_past: GpuPast::default(),
            cut_off: BTreeSet::new(),
            forgets: false,
            emergencies: Vec::new(),
            unreadable: false,
            lost_signals: 0,
            log_cuts: Vec::new(),
            was_short: BTreeSet::new(),
            peaks: BTreeMap::new(),
            slow_save_ms: 0,
            late_until: None,
            may_be_slow: true,
            patience_ms: u64::MAX,
            runs: Vec::new(),
            current: BTreeMap::new(),
            reaped: Vec::new(),
            ledger: BTreeMap::new(),
            clean_exit: None,
            last_boot: None,
            starts: BTreeMap::new(),
            seen: Seen::default(),
        };
        Life {
            machine: Machine(Rc::new(RefCell::new(world))),
            rules: quick_rules(),
            sched: None,
            wild: false,
        }
    }

    fn world<T>(&self, what: impl FnOnce(&mut World) -> T) -> T {
        what(&mut self.machine.0.borrow_mut())
    }

    fn with<T>(&mut self, work: impl FnOnce(&mut Sched) -> T) -> Option<T> {
        if self.sched.is_none() {
            let m = &self.machine;
            // What a dead scheduler had not collected yet, nobody tells us.
            self.world(|w| {
                w.reaped.clear();
                (w.late_until, w.patience_ms) = (None, u64::MAX);
            });
            self.world(|w| w.followed.clear());
            let (boot, build) = self.world(|w| (w.boot_id(), w.os_build.clone()));
            let limit_mb = self.world(|w| w.gpu_system_mb);
            let rules = self.rules.clone();
            let new = move || {
                let parts = Parts {
                    exec: m.clone(),
                    procs: m.clone(),
                    store: m.clone(),
                    clock: m.clone(),
                    memory: m.clone(),
                };
                let mut sched = Scheduler::new(parts, &boot, &build, rules)?;
                if let Some(limit_mb) = limit_mb {
                    sched.set_gpu_limit(limit_mb);
                }
                Ok::<_, StoreError>(sched)
            };
            match alive(new)? {
                Ok(sched) => self.sched = Some(sched),
                // It ends, and launchd starts it again.
                Err(StoreError::CannotSave(_)) => return None,
                Err(other) => panic!("the ledger does not open: {other}"),
            }
        }
        let sched = self.sched.as_mut().expect("just made");
        let result = alive(|| work(sched));
        if result.is_none() {
            self.sched = None;
        }
        result
    }

    /// What the scheduler has no say in.
    fn change_the_surroundings(&mut self) {
        match self.world(|w| w.pick(12)) {
            0..=4 => {
                self.rules = self.world(|w| Rules {
                    reserve_mb: 500 + w.pick(4_000),
                    shares: some_totals(w),
                    gpu_slots: w.roll(2).then(|| 1 + w.pick(4) as u32),
                    gpu_mem_limit_mb: w.roll(2).then(|| 1_000 + w.pick(9_000)),
                    gpu_auto_stop: w.roll(2),
                    gpu_crash_hold: 1 + w.pick(3) as u32,
                    order: match w.pick(6) {
                        0 => RULES.to_vec(),
                        1 => vec![RULES[0], BY_DICE],
                        _ => vec![BY_DICE],
                    },
                    ..quick_rules()
                });
                let rules = self.rules.clone();
                self.world(|w| {
                    w.gpu_may_stop = rules.gpu_auto_stop;
                    w.rules = rules.clone();
                    w.seen.reloads += 1;
                });
                self.with(|s| s.set_rules(rules, None));
            }
            5 | 6 => {
                let limit_mb = self.world(|w| {
                    let limit_mb = (!w.roll(4)).then(|| 2_000 + w.pick(8_000));
                    w.gpu_system_mb = Some(limit_mb);
                    limit_mb
                });
                self.with(|s| s.set_gpu_limit(limit_mb));
            }
            7 => {
                // Somebody has killed it, and the next one has to ask macOS.
                self.sched = None;
                self.world(|w| w.gpu_system_mb = None);
            }
            8 => {
                // An update of the program.
                self.with(|s| s.shut_down().is_ok());
                self.sched = None;
            }
            9 => {
                if self.world(|w| w.roll(3)) {
                    self.with(|s| s.shut_down().is_ok());
                }
                self.sched = None;
                self.world(|w| {
                    w.reboot();
                    if w.roll(4) {
                        w.os_build = format!("build {}", w.boot);
                    }
                });
            }
            _ => self.world(|w| w.now += w.pick(30 * 3_600_000)),
        }
    }

    fn chaos(&mut self) {
        if self.wild && self.world(|w| w.roll(8)) {
            self.change_the_surroundings();
        }
        let what = self.world(|w| w.pick(40));
        let jobs = self.world(|w| w.ledger.len() as u64);
        let job = self.world(|w| w.pick(jobs.max(1)) as JobId + 1);
        match what {
            0..=2 if jobs < 6 => {
                let new = self.world(|w| {
                    let can_stop = !w.roll(3);
                    let need_mb = 200 + w.pick(4_000);
                    let sent_shares = some_shares(w);
                    NewJob {
                        sent_shares,
                        need_mb,
                        stop_mb: (can_stop && w.roll(3)).then(|| need_mb * 5 / 4),
                        level: Level::ALL[w.pick(4) as usize],
                        can_stop,
                        uses_gpu: w.roll(3),
                        submitted_by: format!("tester {}", w.pick(3)),
                        ..new_job(&format!("r{}", w.pick(10)))
                    }
                });
                self.with(|s| s.submit(new, Box::new(|_, _, _| Ok(()))).map(|_| ()));
            }
            15..=17 => self.world(|w| {
                w.outside_mb = if w.roll(3) {
                    3_000 + w.pick(6_500)
                } else {
                    w.pick(3_000)
                };
            }),
            18 => {
                let level = self.world(|w| Level::ALL[w.pick(4) as usize]);
                self.with(|s| s.set_level(job, level, "tests").map(|_| ()));
            }
            19 => {
                let forget = self.world(|w| w.roll(2));
                self.world(|w| w.forgets = forget);
                self.with(|s| s.gpu_resume(forget, "tests").map(|_| ()));
            }
            3 => {
                let force = self.world(|w| w.roll(2));
                self.with(|s| s.cancel(job, "tests", force).map(|_| ()));
            }
            4 | 5 => {
                let may = self.world(|w| {
                    let job = w.ledger.get(&job).map(|e| &e.job);
                    job.is_some_and(|j| j.can_stop && (!j.uses_gpu || w.gpu_may_stop))
                });
                let running = self.world(|w| {
                    w.ledger
                        .get(&job)
                        .is_some_and(|e| !e.job.state.is_finished())
                });
                let answer = self.with(|s| s.stop_for_memory(job).map(|_| ()));
                // A slow ledger may have taken a job that the scheduler has not
                // heard of yet. Then there is nothing to stop.
                let is_known = |s: &Sched| s.live.contains_key(&job);
                let known = self.sched.as_ref().is_some_and(is_known);
                let must_refuse = running && !may && known;
                if must_refuse && answer.is_some() && answer != Some(Err(Refusal::Slow)) {
                    assert_eq!(answer, Some(Err(Refusal::MayNotBeStopped)));
                    self.world(|w| w.seen.protected += 1);
                }
            }
            14 => self.world(|w| {
                // macOS shuts down, or somebody uses `kill`.
                let running: Vec<usize> = (0..w.runs.len())
                    .filter(|&i| w.runs[i].supervisor.is_some() && !w.runs[i].told)
                    .collect();
                if !running.is_empty() {
                    let i = running[w.pick(running.len() as u64) as usize];
                    w.runs[i].told = true;
                    w.runs[i].told_by_others = true;
                }
            }),
            6..=9 => {
                // A retry of a finished job is a new permission to run it.
                let finished = self.world(|w| {
                    let finished = w
                        .ledger
                        .get(&job)
                        .is_some_and(|e| e.job.state.is_finished());
                    if finished {
                        w.starts.insert(job, 0);
                    }
                    finished
                });
                let answer = self.with(|s| s.rerun(job).map(|_| ()));
                if matches!(answer, Some(Err(Refusal::StillRunning(_)))) {
                    assert!(!finished);
                    self.world(|w| w.seen.still_running += 1);
                }
            }
            10 | 11 => self.world(|w| w.kill_a_supervisor()),
            12 => self.world(|w| w.disk_full = !w.disk_full),
            13 if self.world(|w| w.roll(3)) => {
                if self.world(|w| w.roll(2)) {
                    self.with(|s| s.shut_down().is_ok());
                }
                self.sched = None;
                self.world(|w| w.reboot());
            }
            _ => {
                self.with(|s| s.tick());
            }
        }
        self.world(|w| {
            w.now += w.pick(1_500);
            w.step_everyone();
        });
    }

    /// No more faults: everything has to come to an end, and the ledger has to
    /// tell the truth about it.
    fn settle(&mut self) {
        self.world(|w| {
            w.faults = false;
            w.disk_full = false;
            w.outside_mb = 0;
            w.now = w.now.max(w.late_until.unwrap_or(0));
            w.forgets = true;
        });
        self.with(|s| s.gpu_resume(true, "tests")).unwrap().unwrap();
        let limit_mb = self.world(|w| w.gpu_system_mb.unwrap_or_default());
        self.world(|w| w.gpu_system_mb = Some(limit_mb));
        self.with(|s| s.set_gpu_limit(limit_mb));
        let mut pace = Pace::Soon;
        for _ in 0..3_000 {
            pace = self.with(|s| s.tick()).expect("nothing kills it any more");
            if matches!(pace, Pace::Never | Pace::Minute) {
                break;
            }
            self.world(|w| {
                w.now += 500;
                w.step_everyone();
            });
        }
        self.world(|w| {
            let seed = w.seed;
            let open: Vec<_> = w
                .ledger
                .values()
                .filter(|e| !e.job.state.is_finished())
                .collect();
            let runs: Vec<_> = w
                .runs
                .iter()
                .filter(|r| open.iter().any(|e| e.job.id == r.job))
                .collect();
            assert!(
                matches!(pace, Pace::Never | Pace::Minute),
                "seed {seed}: never came to rest: {open:#?}\n{runs:#?}\n{:?}",
                w.current
            );
            for run in &w.runs {
                assert!(
                    run.members.is_empty() && run.supervisor.is_none(),
                    "seed {seed}: left something behind"
                );
            }
            for (id, entry) in &w.ledger {
                let latest = w
                    .runs
                    .iter()
                    .filter(|r| r.job == *id && r.start.is_some())
                    .max_by_key(|r| r.n);
                let own_success = latest.is_some_and(|r| {
                    r.result
                        == Some(Ending::Exited {
                            code: 0,
                            after_stop: false,
                        })
                });
                assert_eq!(
                    entry.job.state == State::Succeeded,
                    own_success,
                    "seed {seed}: job {id} is recorded as {:?}, its last result is {:?}",
                    entry.job.state,
                    latest.map(|r| r.result.clone())
                );
            }
        });
    }
}

/// A small job that may be stopped and does not use the GPU.
fn new_job(request_id: &str) -> NewJob {
    NewJob {
        request_id: request_id.into(),
        command: vec!["work".into()],
        cwd: "/".into(),
        need_mb: 100,
        stop_mb: None,
        remind_secs: None,
        level: Level::Normal,
        can_stop: true,
        uses_gpu: false,
        shares: Shares::new(),
        sent_shares: Shares::new(),
        kind: None,
        submitted_by: "tests".into(),
        line: Line::default(),
    }
}

fn live(seed: u64, wild: bool) -> Seen {
    let mut life = Life::new(seed);
    life.wild = wild;
    DICE.set(seed.wrapping_mul(0xD134_2543_DE82_EF95) | 1);
    for _ in 0..250 {
        life.chaos();
    }
    life.settle();
    life.world(|w| w.seen)
}

/// Says which life it was, whatever has gone wrong in it.
struct Epitaph(u64);

impl Drop for Epitaph {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("to see that again: SIM_SEED={}", self.0);
        }
    }
}

/// Many lives and what they have contained, or only the one that somebody
/// wants to look at again. Then it says nothing about how much has happened.
fn many_lives(count: u64, wild: bool) -> Option<Seen> {
    let from = std::env::var("SIM_SEED").ok().and_then(|s| s.parse().ok());
    let seeds = from.map_or(1..=count, |seed: u64| seed..=seed);
    let mut total = Seen::default();
    for seed in seeds {
        let _epitaph = Epitaph(seed);
        total.add(live(seed, wild));
    }
    println!("{total:?}");
    from.is_none().then_some(total)
}

fn all_happened_often(what_and_how_often: &[(&str, u32)]) {
    for (what, times) in what_and_how_often {
        assert!(
            *times > 100,
            "{what} happened only {times} times, so this proves little"
        );
    }
}

#[test]
fn a_job_can_be_cancelled_even_if_its_files_cannot_be_read() {
    let mut tried = 0;
    for seed in 1..=300 {
        let mut life = Life::new(seed);
        life.world(|w| w.faults = false);
        life.with(|s| {
            s.submit(new_job("r"), Box::new(|_, _, _| Ok(())))
                .map(|_| ())
        });
        let state = |life: &Life| life.world(|w| w.ledger[&1].job.state);
        for _ in 0..100 {
            if state(&life) == State::Running || state(&life).is_finished() {
                break;
            }
            life.with(|s| s.tick());
            life.world(|w| w.now += 10);
        }
        if state(&life) != State::Running {
            continue; // It was over before we could look.
        }
        tried += 1;
        life.world(|w| w.unreadable = true);
        // Whatever becomes of it: without its files nothing is decided.
        for _ in 0..600 {
            life.with(|s| s.tick());
            life.world(|w| w.now += 1_000);
        }
        let view = life.with(|s| s.view(1).unwrap()).unwrap();
        assert_eq!(view.entry.job.state, State::Running, "seed {seed}");
        assert!(view.note.contains("cannot be read"), "{}", view.note);
        life.with(|s| s.cancel(1, "tests", true).map(|_| ()));
        for _ in 0..600 {
            life.with(|s| s.tick());
            life.world(|w| {
                w.now += 1_000;
                w.step_everyone();
            });
        }
        assert_eq!(state(&life), State::Cancelled, "seed {seed}");
        life.world(|w| assert!(!w.runs.iter().any(Run::is_copy), "seed {seed}"));
    }
    assert!(tried > 100, "only {tried} jobs were caught while running");
}

#[test]
fn never_two_copies_whatever_happens() {
    let Some(total) = many_lives(3_000, false) else {
        return;
    };
    all_happened_often(&[
        ("commands", total.commands),
        ("deaths", total.deaths),
        ("reboots", total.reboots),
        ("supervisors killed", total.supervisors_killed),
        ("refusals", total.refusals),
        ("late starts adopted", total.adopted),
        ("reruns refused", total.still_running),
        ("failed saves", total.failed_saves),
        ("a slow ledger", total.slow),
        ("leftovers swept", total.swept),
        ("faster than the stop", total.faster_than_the_stop),
        ("left alone", total.spared),
        ("strays", total.strays),
        ("memory stops refused", total.protected),
        ("jobs that left something behind", total.left_behind),
        ("runs held back because of that", total.held_back),
        ("jobs stopped because of memory", total.memory_stops),
        ("jobs over their limit", total.over_limit),
        ("stops before they were written down", total.emergencies),
        ("jobs that need more than they said", total.uses_more),
        ("starts while room is kept for another", total.kept_free),
        ("crashes with GPU jobs", total.gpu_crashes),
        ("alarms", total.alarms),
    ]);
}

/// The order of the queue can be replaced, the limits cannot: not by an order
/// that changes its mind all the time, not by other settings, and not by
/// starting anew.
#[test]
fn no_order_and_no_settings_get_around_the_limits() {
    let Some(total) = many_lives(2_000, true) else {
        return;
    };
    all_happened_often(&[
        ("commands", total.commands),
        ("deaths", total.deaths),
        ("reboots", total.reboots),
        ("other settings", total.reloads),
        ("memory stops refused", total.protected),
        ("jobs stopped because of memory", total.memory_stops),
        ("GPU jobs stopped because of memory", total.gpu_memory_stops),
        ("jobs over their limit", total.over_limit),
        ("starts while room is kept for another", total.kept_free),
        ("crashes with GPU jobs", total.gpu_crashes),
        ("GPU jobs next to others", total.gpu_neighbours),
        ("jobs that share something", total.shared),
        ("GPU jobs that have to be alone", total.gpu_one_for_now),
    ]);
}
