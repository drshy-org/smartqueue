//! Which changes of state are legal, and what each one does to the counters.

use super::model::{Attempt, Job, Line, Phase, State, Stop};
use super::reconcile::{Count, Verdict};

/// Every change of state goes through this table. A change that is not listed
/// is a bug, and is refused instead of being written to the ledger.
pub fn allowed(from: State, to: State) -> bool {
    use State::*;
    if from == to {
        return !from.is_finished();
    }
    match from {
        Queued => matches!(
            to,
            Running | Requeued | Failed | Cancelled | GaveUp | Interrupted
        ),
        Requeued => matches!(
            to,
            Running | Queued | Failed | Cancelled | GaveUp | Interrupted
        ),
        Running => matches!(
            to,
            Stopping | Requeued | Succeeded | Failed | Interrupted | GaveUp | Cancelled
        ),
        Stopping => matches!(
            to,
            Requeued | Succeeded | Failed | Interrupted | GaveUp | Cancelled
        ),
        // Only an explicit retry brings a finished job back.
        Failed | Interrupted | GaveUp | Cancelled => to == Queued,
        Succeeded => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Illegal {
    pub from: State,
    pub to: State,
}

fn change(job: &mut Job, to: State, reason: String, now: i64) -> Result<(), Illegal> {
    if !allowed(job.state, to) {
        return Err(Illegal {
            from: job.state,
            to,
        });
    }
    job.state = to;
    job.reason = reason;
    job.updated_at = now;
    Ok(())
}

/// End a job that is waiting, so that it will not run.
pub fn end_waiting(job: &mut Job, to: State, reason: String, now: i64) -> Result<(), Illegal> {
    if !job.state.is_waiting() || !to.is_finished() {
        return Err(Illegal {
            from: job.state,
            to,
        });
    }
    change(job, to, reason, now)
}

/// Give the job its next run. The state stays `queued` or `requeued` until the
/// command has really been started.
pub fn begin(job: &mut Job, boot_id: &str, now_ms: u64, now: i64) -> Result<Attempt, Illegal> {
    if !job.state.is_waiting() || job.left_behind {
        return Err(Illegal {
            from: job.state,
            to: State::Running,
        });
    }
    job.last_attempt += 1;
    job.reason = "starting".into();
    job.updated_at = now;
    Ok(Attempt {
        n: job.last_attempt,
        phase: Phase::Starting,
        boot_id: boot_id.to_owned(),
        supervisor_pid: None,
        created_at: now,
        started_at: None,
        ended_at: None,
        exit_code: None,
        signal: None,
        stop: None,
        asked_mb: job.ask_mb,
        held_mb: job.ask_mb,
        peak_mb: 0,
        partly_seen: false,
        began_ms: now_ms,
    })
}

pub fn began(
    job: &mut Job,
    attempt: &mut Attempt,
    supervisor_pid: Option<i32>,
    now: i64,
) -> Result<(), Illegal> {
    // A stop may have been requested while the run was starting.
    let (to, reason) = match &attempt.stop {
        Some(_) => (State::Stopping, "stopping"),
        None => (State::Running, "running"),
    };
    if attempt.stop.is_some() {
        change(job, State::Running, "running".into(), now)?;
    }
    change(job, to, reason.into(), now)?;
    job.start_failures = 0;
    attempt.phase = Phase::Running;
    attempt.supervisor_pid = supervisor_pid.or(attempt.supervisor_pid);
    attempt.started_at = Some(now);
    Ok(())
}

/// Record that a run is to be stopped. An explicit cancel overrides any other
/// reason; nothing overrides a cancel.
pub fn request_stop(
    job: &mut Job,
    attempt: &mut Attempt,
    stop: Stop,
    now: i64,
) -> Result<(), Illegal> {
    use super::model::StopWhy::Cancel;
    let merged = match attempt.stop.take() {
        None => stop,
        Some(old) if stop.why == Cancel && old.why != Cancel => Stop {
            force: old.force || stop.force,
            ..stop
        },
        Some(old) => Stop {
            force: old.force || stop.force,
            ..old
        },
    };
    let running = attempt.phase == Phase::Running;
    attempt.stop = Some(merged);
    if running {
        change(job, State::Stopping, "stopping".into(), now)
    } else {
        // Still starting: say so without claiming that it ever ran.
        job.reason = "cancelling".into();
        job.updated_at = now;
        Ok(())
    }
}

/// Record how a run has ended. `most_mb`: more than this no job can have.
pub fn conclude(
    job: &mut Job,
    attempt: &mut Attempt,
    verdict: &Verdict,
    most_mb: u64,
    now_ms: u64,
    now: i64,
) -> Result<(), Illegal> {
    change(job, verdict.state, verdict.reason.clone(), now)?;
    match verdict.count {
        Count::Nothing => {}
        Count::MemoryStop => job.memory_stops += 1,
        Count::Interruption => job.interruptions += 1,
        Count::StartFailure => job.start_failures += 1,
    }
    if verdict.phase == Phase::Ended {
        job.start_failures = 0;
        // Whatever was kept free for it has served its purpose. Not before
        // this: a start that comes to nothing must not cost the job its turn,
        // and macOS may have no room for its command.
        job.line.served();
    }
    (job.left_behind, job.let_go) = (verdict.left_behind, false);
    if job.state.is_waiting() && verdict.phase == Phase::Ended {
        job.queued_at = now;
        job.line.since_ms = now_ms;
        job.ask_mb = next_ask(job, attempt.peak_mb, most_mb);
    }
    attempt.phase = verdict.phase;
    attempt.exit_code = verdict.exit_code;
    attempt.signal = verdict.signal;
    attempt.ended_at = Some(now);
    if let Some(stop) = &mut attempt.stop {
        stop.done_at = Some(now);
    }
    Ok(())
}

/// A run that has used more than expected will do so again.
fn next_ask(job: &Job, peak_mb: u64, most_mb: u64) -> u64 {
    // With a limit of its own it is stopped before it can use more than that.
    let most_mb = most_mb.min(job.stop_mb.unwrap_or(u64::MAX));
    with_margin(peak_mb).min(most_mb).max(job.need_mb)
}

/// What it needs without the margin: what it was submitted with, or what it
/// has used in an earlier run.
pub fn least_mb(job: &Job, last: Option<&Attempt>) -> u64 {
    let used_mb = (job.ask_mb / 11 * 10).max(last.map_or(0, |run| run.peak_mb));
    used_mb.max(job.need_mb).min(job.ask_mb)
}

pub fn with_margin(used_mb: u64) -> u64 {
    used_mb.saturating_add(used_mb / 10)
}

/// So far it was only asked to end, but now there is no memory left for
/// whoever does not listen. Returns whether that changes anything.
pub fn insist(attempt: &mut Attempt, grace_secs: u32) -> bool {
    match &mut attempt.stop {
        Some(stop) if !stop.force => {
            (stop.force, stop.grace_secs) = (true, grace_secs);
            true
        }
        _ => false,
    }
}

/// Stopping has begun, but there is less time left now. Returns whether that
/// changes anything.
pub fn hurry(attempt: &mut Attempt, grace_secs: u32) -> bool {
    match &mut attempt.stop {
        Some(stop) if stop.grace_secs > grace_secs => {
            stop.grace_secs = grace_secs;
            true
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryRefused {
    NotFinished,
    AlreadySucceeded,
}

/// Put a finished job back in line under the same number, behind all others.
/// `line_no` is a new one, `peak_mb` what its last run has used.
pub fn retry(
    job: &mut Job,
    line_no: i64,
    peak_mb: u64,
    most_mb: u64,
    now_ms: u64,
    now: i64,
) -> Result<(), RetryRefused> {
    match job.state {
        State::Succeeded => return Err(RetryRefused::AlreadySucceeded),
        s if !s.is_finished() => return Err(RetryRefused::NotFinished),
        _ => {}
    }
    job.ask_mb = next_ask(job, peak_mb, most_mb);
    job.line = Line {
        number: line_no,
        since_ms: now_ms,
        ..Line::default()
    };
    job.state = State::Queued;
    job.reason = "waiting to start".into();
    job.memory_stops = 0;
    job.interruptions = 0;
    job.start_failures = 0;
    job.queued_at = now;
    job.updated_at = now;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::model::StopWhy;
    use super::super::reconcile_tests::{job, stop};
    use std::collections::BTreeSet;

    use super::*;

    const MOST: u64 = 50_000;

    fn waiting() -> Job {
        Job {
            state: State::Queued,
            last_attempt: 0,
            ..job()
        }
    }

    fn verdict(state: State, phase: Phase, count: Count) -> Verdict {
        Verdict {
            state,
            phase,
            count,
            exit_code: None,
            signal: None,
            reason: "why".into(),
            left_behind: false,
        }
    }

    #[test]
    fn finished_jobs_only_come_back_through_retry() {
        for &from in State::ALL {
            for &to in State::ALL {
                if from.is_finished() {
                    assert_eq!(
                        allowed(from, to),
                        to == State::Queued && from != State::Succeeded,
                        "{from:?} -> {to:?}"
                    );
                }
                if from.is_waiting() {
                    assert!(
                        !(allowed(from, to) && matches!(to, State::Succeeded | State::Stopping)),
                        "{from:?} -> {to:?}"
                    );
                }
            }
        }
        assert!(
            !allowed(State::Stopping, State::Running),
            "a stop is never taken back"
        );
        assert!(!allowed(State::Running, State::Queued));
    }

    #[test]
    fn no_room_for_the_command_does_not_cost_a_job_its_turn() {
        use super::super::model::Ending;
        use super::super::reconcile::{Boot, Facts, Paper, Step, decide};
        let mut job = waiting();
        (1..=4).for_each(|other| job.line.pass(other));
        (job.line.mem_kept_ms, job.line.shares_kept_ms) = (Some(6), Some(7));
        let line = job.line.clone();
        let rules = super::super::rules::Rules::for_machine(65_536, 1_000_000);
        // The supervisor has left its first file and then found no room.
        let facts = Facts {
            boot: Boot::Same,
            lock_held: false,
            supervisor_alive: false,
            members: 0,
            left_alone: 0,
            strays: 0,
            had_members: false,
            start: Paper::Read(()),
            refused: false,
            result: Paper::Read(Ending::NoRoom { why: "x".into() }),
            voided: false,
            start_excused: false,
            supervisor_failed: false,
            waited_ms: 0,
            leftover_ms: 0,
        };
        let mut run = begin(&mut job, "boot", 8, 1).unwrap();
        assert_eq!(decide(&job, &run, &facts, &rules), Step::Began);
        began(&mut job, &mut run, None, 1).unwrap();
        let Step::Conclude(verdict) = decide(&job, &run, &facts, &rules) else {
            panic!("it is over");
        };
        conclude(&mut job, &mut run, &verdict, MOST, 9, 2).unwrap();
        assert_eq!(verdict.phase, Phase::Void, "it does not count as a run");
        assert_eq!(job.line, line);
    }

    #[test]
    fn names_survive_a_round_trip() {
        for &state in State::ALL {
            assert_eq!(State::parse(state.as_str()), Some(state));
            assert_eq!(
                serde_json::to_string(&state).unwrap(),
                format!("\"{}\"", state.as_str())
            );
        }
        assert_eq!(State::parse("paused"), None);
    }

    #[test]
    fn whoever_passes_twice_counts_once() {
        let mut job = waiting();
        for by in [5, 6, 5, 7, 6] {
            job.line.pass(by);
        }
        assert_eq!(job.line.passed_over, 3);
        job.line.mem_kept_ms = Some(1);
        job.line.served();
        assert_eq!(
            job.line,
            Line {
                number: job.line.number,
                ..Line::default()
            }
        );
        job.line.pass(5);
        assert_eq!(job.line.passed_over, 1, "a new wait begins from nothing");
    }

    #[test]
    fn a_whole_life() {
        let mut job = waiting();
        let mut run = begin(&mut job, "boot", 0, 1).unwrap();
        assert_eq!(
            (job.state, job.last_attempt, run.n, run.phase),
            (State::Queued, 1, 1, Phase::Starting)
        );
        job.start_failures = 2;
        began(&mut job, &mut run, Some(50), 2).unwrap();
        assert_eq!(
            (job.state, job.start_failures, run.supervisor_pid),
            (State::Running, 0, Some(50))
        );
        assert_eq!(
            begin(&mut job, "boot", 0, 3),
            Err(Illegal {
                from: State::Running,
                to: State::Running
            })
        );
        request_stop(&mut job, &mut run, stop(StopWhy::Memory), 3).unwrap();
        assert_eq!(job.state, State::Stopping);
        conclude(
            &mut job,
            &mut run,
            &verdict(State::Requeued, Phase::Ended, Count::MemoryStop),
            MOST,
            0,
            4,
        )
        .unwrap();
        assert_eq!(
            (job.state, job.memory_stops, job.queued_at),
            (State::Requeued, 1, 4)
        );
        assert_eq!(run.stop.as_ref().unwrap().done_at, Some(4));
        let run = begin(&mut job, "boot", 0, 5).unwrap();
        assert_eq!((run.n, job.state), (2, State::Requeued));
    }

    #[test]
    fn nothing_starts_while_something_of_the_last_run_is_left() {
        let mut job = waiting();
        let mut run = begin(&mut job, "boot", 0, 1).unwrap();
        began(&mut job, &mut run, None, 2).unwrap();
        let ended = Verdict {
            left_behind: true,
            ..verdict(State::Failed, Phase::Ended, Count::Nothing)
        };
        conclude(&mut job, &mut run, &ended, MOST, 0, 3).unwrap();
        retry(&mut job, 9, 0, MOST, 0, 4).unwrap();
        assert!(job.left_behind, "asking for it does not make it go away");
        assert!(begin(&mut job, "boot", 0, 5).is_err());
        job.left_behind = false;
        assert_eq!(begin(&mut job, "boot", 0, 6).unwrap().n, 2);
    }

    #[test]
    fn cancel_wins_over_every_other_reason() {
        let mut job = job();
        let mut run = super::super::reconcile_tests::attempt(Phase::Running);
        let memory = Stop {
            force: false,
            ..stop(StopWhy::Memory)
        };
        request_stop(&mut job, &mut run, memory.clone(), 1).unwrap();
        request_stop(&mut job, &mut run, stop(StopWhy::Cancel), 2).unwrap();
        assert_eq!(run.stop.as_ref().unwrap().why, StopWhy::Cancel);
        request_stop(&mut job, &mut run, memory, 3).unwrap();
        let end = run.stop.as_ref().unwrap();
        assert_eq!(
            (end.why, end.force),
            (StopWhy::Cancel, true),
            "neither the reason nor force is taken back"
        );
    }

    #[test]
    fn cancelling_a_start_does_not_claim_that_it_ran() {
        let mut job = waiting();
        let mut run = begin(&mut job, "boot", 0, 1).unwrap();
        request_stop(&mut job, &mut run, stop(StopWhy::Cancel), 2).unwrap();
        assert_eq!(
            (job.state, job.reason.as_str()),
            (State::Queued, "cancelling")
        );
        // It turns out to be running: then it is stopped like any other.
        began(&mut job, &mut run, None, 3).unwrap();
        assert_eq!(job.state, State::Stopping);
    }

    #[test]
    fn counters() {
        for (count, expected) in [
            (Count::Nothing, (0, 0, 0)),
            (Count::MemoryStop, (1, 0, 0)),
            (Count::Interruption, (0, 1, 0)),
            (Count::StartFailure, (0, 0, 1)),
        ] {
            let mut job = waiting();
            let mut run = begin(&mut job, "boot", 0, 1).unwrap();
            let phase = if count == Count::StartFailure {
                Phase::Void
            } else {
                Phase::Ended
            };
            conclude(
                &mut job,
                &mut run,
                &verdict(State::Requeued, phase, count),
                MOST,
                0,
                9,
            )
            .unwrap();
            assert_eq!(
                (job.memory_stops, job.interruptions, job.start_failures),
                expected
            );
            assert_eq!(
                job.queued_at,
                if phase == Phase::Ended { 9 } else { 0 },
                "a failed start keeps its place"
            );
        }
    }

    #[test]
    fn retry_starts_over_under_the_same_number() {
        for &state in State::ALL {
            let mut job = Job {
                state,
                memory_stops: 3,
                interruptions: 2,
                start_failures: 1,
                last_attempt: 4,
                ..job()
            };
            match state {
                State::Succeeded => {
                    assert_eq!(
                        retry(&mut job, 9, 0, MOST, 0, 1),
                        Err(RetryRefused::AlreadySucceeded)
                    )
                }
                s if !s.is_finished() => {
                    assert_eq!(
                        retry(&mut job, 9, 0, MOST, 0, 1),
                        Err(RetryRefused::NotFinished)
                    )
                }
                _ => {
                    retry(&mut job, 9, 0, MOST, 0, 1).unwrap();
                    assert_eq!(
                        (job.memory_stops, job.interruptions, job.start_failures),
                        (0, 0, 0)
                    );
                    assert_eq!((job.id, job.last_attempt, job.state), (1, 4, State::Queued));
                }
            }
        }
    }

    #[test]
    fn the_next_run_asks_for_what_the_last_one_needed() {
        // Submitted with, limit of its own, used: what the next one asks for.
        for (need, limit, peak, ask) in [
            (1_000, None, 900, 1_000),
            (1_000, None, 2_000, 2_200),
            (1_000, None, 49_000, MOST),
            (1_000, Some(1_250), 1_240, 1_250),
        ] {
            let mut job = Job {
                need_mb: need,
                stop_mb: limit,
                ..waiting()
            };
            let mut run = begin(&mut job, "boot", 0, 1).unwrap();
            run.peak_mb = peak;
            let ended = verdict(State::Requeued, Phase::Ended, Count::Interruption);
            conclude(&mut job, &mut run, &ended, MOST, 70, 2).unwrap();
            assert_eq!((job.ask_mb, job.line.since_ms), (ask, 70));
            assert_eq!(job.need_mb, need, "what was submitted is not changed");
        }
    }

    #[test]
    fn a_stopped_job_keeps_its_place_and_a_retried_one_goes_to_the_end() {
        let mut job = waiting();
        job.line = Line {
            number: 3,
            place: Some(2),
            since_ms: 5,
            passed_over: 4,
            passed_by: BTreeSet::from([8, 9]),
            mem_kept_ms: Some(6),
            shares_kept_ms: Some(7),
        };
        let kept = |job: &Job| {
            (
                job.line.passed_over,
                job.line.mem_kept_ms,
                job.line.shares_kept_ms,
            )
        };
        // A start that comes to nothing changes nothing about it.
        let mut run = begin(&mut job, "boot", 8, 1).unwrap();
        let void = verdict(State::Requeued, Phase::Void, Count::StartFailure);
        conclude(&mut job, &mut run, &void, MOST, 9, 2).unwrap();
        assert_eq!(kept(&job), (4, Some(6), Some(7)));
        assert_eq!(job.line.since_ms, 5);
        let mut run = begin(&mut job, "boot", 8, 1).unwrap();
        began(&mut job, &mut run, None, 1).unwrap();
        let ended = verdict(State::Requeued, Phase::Ended, Count::MemoryStop);
        conclude(&mut job, &mut run, &ended, MOST, 9, 2).unwrap();
        assert_eq!(kept(&job), (0, None, None));
        assert_eq!((job.line.number, job.line.place), (3, Some(2)));
        job.state = State::GaveUp;
        retry(&mut job, 11, 0, MOST, 10, 3).unwrap();
        let end = Line {
            number: 11,
            since_ms: 10,
            ..Line::default()
        };
        assert_eq!(job.line, end);
    }

    #[test]
    fn hurrying_never_gives_more_time() {
        let mut run = super::super::reconcile_tests::attempt(Phase::Running);
        assert!(!hurry(&mut run, 3));
        run.stop = Some(stop(StopWhy::Memory));
        assert!(hurry(&mut run, 3));
        assert!(!hurry(&mut run, 3));
        assert!(!hurry(&mut run, 10));
        assert_eq!(run.stop.unwrap().grace_secs, 3);
    }
}
