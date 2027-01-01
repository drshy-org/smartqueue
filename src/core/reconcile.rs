//! What to do about one run, given what can be seen of it right now.
//!
//! The same function answers during normal running and after a crash or a
//! reboot, so there is only one set of rules to get right.
//!
//! Callers must look at the processes *before* they read the files. A
//! supervisor saves the result and then lets go of the lock; reading in the
//! other order could find no result, then no process, and lose a finished run.

use super::model::{Attempt, Ending, Job, Phase, State, Stop, StopWhy};
use super::rules::Rules;
use super::units::size;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boot {
    /// The machine has not restarted since the run was started.
    Same,
    /// It has. `clean`: the scheduler had shut down properly before that.
    Restarted { clean: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Paper<T> {
    Missing,
    Unreadable,
    Read(T),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub boot: Boot,
    /// Somebody holds the job's lock.
    pub lock_held: bool,
    pub supervisor_alive: bool,
    /// Living processes of the job, not counting the supervisor.
    pub members: usize,
    /// More that may belong to it, but must not be stopped.
    pub left_alone: usize,
    /// Even more, but they may just as well belong to another job. So the job
    /// need not even wait a moment for them.
    pub strays: usize,
    /// At least one process of the job has been seen in the course of this run.
    pub had_members: bool,
    /// `attempt-N.start.json`: the command was, or was about to be, started.
    pub start: Paper<()>,
    /// `attempt-N.refused.json`: the supervisor declined to start the command.
    pub refused: bool,
    pub result: Paper<Ending>,
    /// The run has been withdrawn: `current` no longer names it.
    pub voided: bool,
    /// It is not the fault of the job that it did not start: the supervisor
    /// could not write to disk, or the scheduler was in the way.
    pub start_excused: bool,
    /// The supervisor is known to have exited, or never came to life.
    pub supervisor_failed: bool,
    /// Since the run was started, or since it was withdrawn if it was.
    pub waited_ms: u64,
    /// Since the main command was first seen to have ended.
    pub leftover_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Note {
    None,
    /// The supervisor is gone, the job is not. Its exit code is lost.
    LostSupervisor,
    /// The command has ended but its result is not on disk yet.
    ResultPending,
    /// The main command has ended; some of its child processes have not. They
    /// get a moment to end by themselves.
    Leftovers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Nothing,
    MemoryStop,
    Interruption,
    StartFailure,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub state: State,
    pub phase: Phase,
    pub count: Count,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub reason: String,
    /// Something that may be a part of the run is still there. The job has
    /// ended all the same, but must not run again before that is gone.
    pub left_behind: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Starting, nothing to decide yet.
    KeepWaiting,
    /// The command has been started: the run counts as running from now on.
    Began,
    /// Withdraw the run (change `current`), then look again.
    Void,
    /// Someone holds the lock but left no trace. Never start another copy.
    Unclear,
    Watch(Note),
    /// A stop was requested and processes remain: see it through.
    KeepStopping,
    /// Clean up child processes that outlived the main command.
    SweepLeftovers,
    Conclude(Verdict),
}

pub fn decide(job: &Job, attempt: &Attempt, facts: &Facts, rules: &Rules) -> Step {
    let same_boot = facts.boot == Boot::Same;
    // After a restart nothing of the old run can be alive, whatever the lock
    // file or a reused process number may suggest.
    let alive = same_boot
        && (facts.lock_held || facts.supervisor_alive || facts.members + facts.left_alone > 0);
    let started = attempt.phase == Phase::Running || facts.start != Paper::Missing;

    if !started {
        return not_started(job, attempt, facts, rules, alive, same_boot);
    }
    if attempt.phase == Phase::Starting {
        // Record the start first, even if it is all over already, so that the
        // ledger tells the whole story.
        return Step::Began;
    }
    if alive {
        return while_alive(job, attempt, facts, rules);
    }
    Step::Conclude(Verdict {
        left_behind: same_boot && facts.strays > 0,
        ..after_the_end(job, attempt, facts, rules)
    })
}

/// Whoever has needed more than the machine can give will do so again. To run
/// it once more would only fill the memory once more.
fn if_it_fits(verdict: Verdict, attempt: &Attempt, rules: &Rules) -> Verdict {
    if verdict.state != State::Requeued || attempt.peak_mb <= rules.most_mb() {
        return verdict;
    }
    Verdict {
        state: State::GaveUp,
        reason: format!(
            "it used {}, and jobs can have at most {} on this machine",
            size(attempt.peak_mb),
            size(rules.most_mb())
        ),
        ..verdict
    }
}

fn not_started(
    job: &Job,
    attempt: &Attempt,
    facts: &Facts,
    rules: &Rules,
    alive: bool,
    same_boot: bool,
) -> Step {
    if !same_boot {
        return Step::Conclude(never_ran(
            job,
            attempt,
            Count::Nothing,
            rules,
            "the machine restarted before the command was started",
        ));
    }
    if !facts.voided {
        let cancelled = attempt.stop.is_some();
        let timed_out = facts.waited_ms >= rules.start_timeout_ms;
        return if cancelled || timed_out || facts.supervisor_failed || facts.refused {
            Step::Void
        } else {
            Step::KeepWaiting
        };
    }
    if alive {
        return if facts.waited_ms < rules.start_timeout_ms {
            Step::KeepWaiting
        } else {
            Step::Unclear
        };
    }
    let count = if facts.start_excused {
        Count::Nothing
    } else {
        Count::StartFailure
    };
    Step::Conclude(never_ran(
        job,
        attempt,
        count,
        rules,
        "the supervisor did not start",
    ))
}

fn never_ran(job: &Job, attempt: &Attempt, count: Count, rules: &Rules, why: &str) -> Verdict {
    if let Some(stop) = &attempt.stop {
        return Verdict {
            phase: Phase::Void,
            ..stopped(job, attempt, stop, rules)
        };
    }
    let (state, reason) =
        if count == Count::StartFailure && job.start_failures + 1 >= rules.max_start_failures {
            (
                State::Failed,
                format!(
                    "could not be started {} times in a row: {why}",
                    rules.max_start_failures
                ),
            )
        } else {
            (
                back_in_line(attempt),
                format!("waiting to start again: {why}"),
            )
        };
    Verdict {
        state,
        phase: Phase::Void,
        count,
        exit_code: None,
        signal: None,
        reason,
        left_behind: false,
    }
}

/// A run that never started leaves the job where it was: `queued` before the
/// first real run, `requeued` after one.
fn back_in_line(attempt: &Attempt) -> State {
    if attempt.n > 1 {
        State::Requeued
    } else {
        State::Queued
    }
}

fn while_alive(job: &Job, attempt: &Attempt, facts: &Facts, rules: &Rules) -> Step {
    if attempt.stop.is_some() {
        return Step::KeepStopping;
    }
    if facts.supervisor_alive {
        // The supervisor is the only one left, and it leaves only after the
        // result is safely on disk.
        let pending = facts.had_members
            && facts.members + facts.left_alone == 0
            && facts.result == Paper::Missing;
        return Step::Watch(if pending {
            Note::ResultPending
        } else {
            Note::None
        });
    }
    if facts.result == Paper::Missing || facts.result == Paper::Unreadable {
        return Step::Watch(Note::LostSupervisor);
    }
    if facts.leftover_ms < rules.leftover_wait_ms {
        return Step::Watch(Note::Leftovers);
    }
    // If something is left alone, stopping the others could take away what it
    // depends on.
    let sweep = job.auto_stoppable() && facts.members > 0 && facts.left_alone == 0;
    if sweep && facts.leftover_ms < rules.leftover_wait_ms + rules.stuck_after_ms {
        return Step::SweepLeftovers;
    }
    // What was submitted has ended and its result is known. A service that it
    // has started, or a process that nobody can explain, may stay for days.
    Step::Conclude(Verdict {
        left_behind: true,
        ..after_the_end(job, attempt, facts, rules)
    })
}

fn after_the_end(job: &Job, attempt: &Attempt, facts: &Facts, rules: &Rules) -> Verdict {
    if_it_fits(how_it_ended(job, attempt, facts, rules), attempt, rules)
}

fn how_it_ended(job: &Job, attempt: &Attempt, facts: &Facts, rules: &Rules) -> Verdict {
    let restarted = facts.boot != Boot::Same;
    let own = |state, exit_code, signal, reason: String| Verdict {
        state,
        phase: Phase::Ended,
        count: Count::Nothing,
        exit_code,
        signal,
        reason,
        left_behind: false,
    };
    let (exit_code, signal, after_stop) = match &facts.result {
        Paper::Read(Ending::NotStarted { why }) => {
            return own(
                State::Failed,
                None,
                None,
                format!("the command could not be started: {why}"),
            );
        }
        Paper::Read(Ending::NoRoom { why }) => {
            return match &attempt.stop {
                Some(stop) => stopped(job, attempt, stop, rules),
                None => Verdict {
                    phase: Phase::Void,
                    ..own(
                        State::Requeued,
                        None,
                        None,
                        format!("waiting to start again: macOS had no room for its command: {why}"),
                    )
                },
            };
        }
        Paper::Read(Ending::StoppedBeforeStart) => (None, None, true),
        Paper::Read(Ending::Exited { code, after_stop }) => (Some(*code), None, *after_stop),
        Paper::Read(Ending::Signalled { signal, after_stop }) => (None, Some(*signal), *after_stop),
        Paper::Missing | Paper::Unreadable => {
            return match &attempt.stop {
                Some(stop) => stopped(job, attempt, stop, rules),
                None => interrupted(job, facts.boot, rules, "it was cut off and left no result"),
            };
        }
    };
    if after_stop {
        let verdict = match &attempt.stop {
            Some(stop) => stopped(job, attempt, stop, rules),
            // Somebody else asked it to stop, most likely macOS shutting down.
            None => interrupted(
                job,
                facts.boot,
                rules,
                "it was asked to stop, but not by us",
            ),
        };
        return Verdict {
            exit_code,
            signal,
            ..verdict
        };
    }
    match (exit_code, signal) {
        (Some(0), _) => own(State::Succeeded, exit_code, None, "finished".into()),
        (Some(code), _) => own(State::Failed, exit_code, None, format!("exit code {code}")),
        (None, Some(sig)) if restarted => Verdict {
            signal: Some(sig),
            ..interrupted(job, facts.boot, rules, "it was cut off by a restart")
        },
        (None, Some(9)) => own(
            State::Failed,
            None,
            signal,
            "killed by signal 9, not by the scheduler; macOS does that when memory runs out".into(),
        ),
        (None, Some(sig)) => own(
            State::Failed,
            None,
            signal,
            format!("killed by signal {sig}"),
        ),
        (None, None) => unreachable!("only a run stopped before its start has neither"),
    }
}

/// Where a command was typed, if it cannot be found out.
pub const NO_FOLDER: &str = "a folder that is gone";

/// Of whoever types a command only the folder is known, and that did nothing.
pub fn by(who: &str) -> String {
    let is_folder = who.starts_with('/') || who == NO_FOLDER;
    let word = if is_folder { "from" } else { "by" };
    format!("{word} {who}")
}

/// Why it was stopped, with the numbers of the moment when that was decided.
fn memory_ran_low(stop: &Stop) -> String {
    if stop.numbers.is_empty() {
        return "memory ran low".into();
    }
    format!("memory ran low ({})", stop.numbers)
}

fn stopped(job: &Job, attempt: &Attempt, stop: &Stop, rules: &Rules) -> Verdict {
    let (state, count, reason) = match stop.why {
        StopWhy::Cancel => (
            State::Cancelled,
            Count::Nothing,
            format!("cancelled {}", by(&stop.who)),
        ),
        StopWhy::OverLimit => (
            State::GaveUp,
            Count::Nothing,
            format!(
                "it used {} and was submitted with a limit of {}; it would do so again, so it is not run again by itself",
                size(attempt.peak_mb),
                size(job.stop_mb.unwrap_or(0))
            ),
        ),
        StopWhy::Memory if !job.can_stop => (
            State::Interrupted,
            Count::MemoryStop,
            format!(
                "stopped because {}; it is marked as not safe to run again, so use retry if you want to",
                memory_ran_low(stop)
            ),
        ),
        StopWhy::Memory if job.memory_stops + 1 >= rules.max_memory_stops => (
            State::GaveUp,
            Count::MemoryStop,
            format!(
                "stopped {} times because {}",
                job.memory_stops + 1,
                memory_ran_low(stop)
            ),
        ),
        StopWhy::Forgotten => (
            State::Interrupted,
            Count::Nothing,
            "it was being stopped when the ledger was lost, and nobody can say why; use retry if you want to".into(),
        ),
        StopWhy::Memory => (
            State::Requeued,
            Count::MemoryStop,
            format!(
                "stopped because {}, not because of an error; it will run again by itself, do not resubmit",
                memory_ran_low(stop)
            ),
        ),
    };
    Verdict {
        state,
        phase: Phase::Ended,
        count,
        exit_code: None,
        signal: None,
        reason,
        left_behind: false,
    }
}

fn interrupted(job: &Job, boot: Boot, rules: &Rules, what: &str) -> Verdict {
    let times = job.interruptions + 1;
    let gpu_after_crash = job.uses_gpu && boot == Boot::Restarted { clean: false };
    let (state, reason) = if !job.can_stop {
        (
            State::Interrupted,
            format!("{what}; it is marked as not safe to run again, so use retry if you want to"),
        )
    } else if gpu_after_crash {
        (
            State::Interrupted,
            format!(
                "{what} when the machine went down unexpectedly; GPU jobs are not run again by themselves after that"
            ),
        )
    } else if times >= rules.max_interruptions {
        (
            State::Interrupted,
            format!(
                "{what}; that was interruption number {times}, so it is not run again by itself"
            ),
        )
    } else {
        (
            State::Requeued,
            format!("{what}; it will run again by itself, do not resubmit"),
        )
    };
    Verdict {
        state,
        phase: Phase::Ended,
        count: Count::Interruption,
        exit_code: None,
        signal: None,
        reason,
        left_behind: false,
    }
}
