use super::model::{Attempt, Ending, Job, Level, Line, Phase, State, Stop, StopWhy};
use super::reconcile::{Boot, Count, Facts, Note, Paper, Step, Verdict, decide};
use super::rules::Rules;
use super::state;

pub fn job() -> Job {
    Job {
        id: 1,
        request_id: "r".into(),
        command: vec!["true".into()],
        cwd: "/".into(),
        need_mb: 1,
        ask_mb: 1,
        stop_mb: None,
        sent_need_mb: 1,
        sent_stop_mb: None,
        remind_secs: None,
        level: Level::Normal,
        level_set: None,
        can_stop: true,
        uses_gpu: false,
        shares: Default::default(),
        sent_shares: Default::default(),
        kind: None,
        state: State::Running,
        reason: String::new(),
        submitted_by: "tests".into(),
        memory_stops: 0,
        interruptions: 0,
        start_failures: 0,
        last_attempt: 1,
        left_behind: false,
        let_go: false,
        submitted_at: 0,
        queued_at: 0,
        updated_at: 0,
        line: Line::default(),
    }
}

pub fn attempt(phase: Phase) -> Attempt {
    Attempt {
        n: 1,
        phase,
        boot_id: "boot".into(),
        supervisor_pid: None,
        created_at: 0,
        started_at: None,
        ended_at: None,
        exit_code: None,
        signal: None,
        stop: None,
        asked_mb: 1,
        held_mb: 1,
        peak_mb: 0,
        partly_seen: false,
        began_ms: 0,
    }
}

pub fn stop(why: StopWhy) -> Stop {
    Stop {
        why,
        who: "someone".into(),
        force: true,
        grace_secs: 10,
        numbers: String::new(),
        asked_at: 0,
        done_at: None,
    }
}

/// Nothing is alive and nothing is on disk.
fn nothing() -> Facts {
    Facts {
        boot: Boot::Same,
        lock_held: false,
        supervisor_alive: false,
        members: 0,
        strays: 0,
        left_alone: 0,
        had_members: false,
        start: Paper::Missing,
        refused: false,
        result: Paper::Missing,
        voided: false,
        start_excused: false,
        supervisor_failed: false,
        waited_ms: 0,
        leftover_ms: 0,
    }
}

fn started() -> Facts {
    Facts {
        start: Paper::Read(()),
        ..nothing()
    }
}

fn running() -> Facts {
    Facts {
        lock_held: true,
        supervisor_alive: true,
        members: 1,
        had_members: true,
        ..started()
    }
}

fn ended(ending: Ending) -> Facts {
    Facts {
        result: Paper::Read(ending),
        ..started()
    }
}

fn exited(code: i32, after_stop: bool) -> Facts {
    ended(Ending::Exited { code, after_stop })
}

fn killed(signal: i32, after_stop: bool) -> Facts {
    ended(Ending::Signalled { signal, after_stop })
}

/// Jobs can have at most 55,706 MB.
pub fn rules() -> Rules {
    Rules::for_machine(65_536, 1_000_000)
}

fn step(job: &Job, attempt: &Attempt, facts: &Facts) -> Step {
    decide(job, attempt, facts, &rules())
}

fn verdict(job: &Job, attempt: &Attempt, facts: &Facts) -> Verdict {
    match step(job, attempt, facts) {
        Step::Conclude(verdict) => verdict,
        other => panic!("expected an outcome, got {other:?}"),
    }
}

fn run() -> Attempt {
    attempt(Phase::Running)
}

fn stopping(why: StopWhy) -> Attempt {
    Attempt {
        stop: Some(stop(why)),
        ..run()
    }
}

const RESTARTED: Boot = Boot::Restarted { clean: true };
const CRASHED: Boot = Boot::Restarted { clean: false };

#[test]
fn a_start_is_awaited_then_withdrawn() {
    let (job, starting) = (
        Job {
            state: State::Queued,
            ..job()
        },
        attempt(Phase::Starting),
    );
    assert_eq!(step(&job, &starting, &nothing()), Step::KeepWaiting);
    let held = Facts {
        lock_held: true,
        waited_ms: 29_999,
        ..nothing()
    };
    assert_eq!(step(&job, &starting, &held), Step::KeepWaiting);
    for facts in [
        Facts {
            waited_ms: 30_000,
            ..nothing()
        },
        Facts {
            waited_ms: 30_000,
            lock_held: true,
            ..nothing()
        },
        Facts {
            supervisor_failed: true,
            ..nothing()
        },
        Facts {
            refused: true,
            ..nothing()
        },
    ] {
        assert_eq!(step(&job, &starting, &facts), Step::Void, "{facts:?}");
    }
    let cancelled = Attempt {
        stop: Some(stop(StopWhy::Cancel)),
        ..starting
    };
    assert_eq!(step(&job, &cancelled, &nothing()), Step::Void);
}

#[test]
fn a_withdrawn_run_that_started_after_all_counts_as_running() {
    let starting = attempt(Phase::Starting);
    let facts = Facts {
        voided: true,
        ..running()
    };
    assert_eq!(step(&job(), &starting, &facts), Step::Began);
    let unreadable = Facts {
        start: Paper::Unreadable,
        ..facts
    };
    assert_eq!(step(&job(), &starting, &unreadable), Step::Began);
}

#[test]
fn a_withdrawn_run_with_a_held_lock_is_never_replaced() {
    let starting = attempt(Phase::Starting);
    let facts = Facts {
        voided: true,
        lock_held: true,
        ..nothing()
    };
    assert_eq!(step(&job(), &starting, &facts), Step::KeepWaiting);
    let late = Facts {
        waited_ms: 30_000,
        ..facts.clone()
    };
    assert_eq!(step(&job(), &starting, &late), Step::Unclear);
    let refused = Facts {
        refused: true,
        ..late
    };
    assert_eq!(step(&job(), &starting, &refused), Step::Unclear);
}

#[test]
fn a_withdrawn_run_that_never_started_goes_back_in_line() {
    let starting = attempt(Phase::Starting);
    let facts = Facts {
        voided: true,
        ..nothing()
    };
    let v = verdict(&job(), &starting, &facts);
    assert_eq!(
        (v.state, v.phase, v.count),
        (State::Queued, Phase::Void, Count::StartFailure)
    );
    let second = Attempt {
        n: 2,
        ..starting.clone()
    };
    assert_eq!(verdict(&job(), &second, &facts).state, State::Requeued);
    let twice = Job {
        start_failures: 2,
        ..job()
    };
    assert_eq!(verdict(&twice, &starting, &facts).state, State::Failed);
    // A full disk is not the job's fault, however often it happens.
    let full = Facts {
        start_excused: true,
        ..facts.clone()
    };
    let v = verdict(&twice, &starting, &full);
    assert_eq!((v.state, v.count), (State::Queued, Count::Nothing));
    let cancelled = Attempt {
        stop: Some(stop(StopWhy::Cancel)),
        ..starting
    };
    let v = verdict(&job(), &cancelled, &facts);
    assert_eq!((v.state, v.phase), (State::Cancelled, Phase::Void));
}

#[test]
fn a_restart_before_the_start_costs_nothing() {
    let starting = attempt(Phase::Starting);
    for boot in [RESTARTED, CRASHED] {
        // The lock and process numbers of the previous boot mean nothing.
        let facts = Facts {
            boot,
            lock_held: true,
            members: 3,
            ..nothing()
        };
        let v = verdict(
            &Job {
                uses_gpu: true,
                can_stop: false,
                ..job()
            },
            &starting,
            &facts,
        );
        assert_eq!((v.state, v.count), (State::Queued, Count::Nothing));
    }
}

#[test]
fn while_alive_a_run_is_watched() {
    assert_eq!(step(&job(), &run(), &running()), Step::Watch(Note::None));
    let pending = Facts {
        members: 0,
        ..running()
    };
    assert_eq!(
        step(&job(), &run(), &pending),
        Step::Watch(Note::ResultPending)
    );
    let left_alone = Facts {
        left_alone: 1,
        ..pending.clone()
    };
    assert_eq!(step(&job(), &run(), &left_alone), Step::Watch(Note::None));
    // Right after the start the command has not been seen yet. That is no
    // reason to say that it has ended.
    let early = Facts {
        had_members: false,
        ..pending
    };
    assert_eq!(step(&job(), &run(), &early), Step::Watch(Note::None));
    let lost = Facts {
        supervisor_alive: false,
        ..running()
    };
    assert_eq!(
        step(&job(), &run(), &lost),
        Step::Watch(Note::LostSupervisor)
    );
    // Any one of the three signs of life is enough.
    for facts in [
        Facts {
            lock_held: true,
            ..started()
        },
        Facts {
            members: 1,
            ..started()
        },
        Facts {
            supervisor_alive: true,
            members: 1,
            ..started()
        },
    ] {
        assert!(
            matches!(step(&job(), &run(), &facts), Step::Watch(_)),
            "{facts:?}"
        );
    }
}

#[test]
fn a_requested_stop_is_seen_through() {
    for why in [StopWhy::Cancel, StopWhy::Memory, StopWhy::OverLimit] {
        assert_eq!(step(&job(), &stopping(why), &running()), Step::KeepStopping);
        let lost = Facts {
            supervisor_alive: false,
            ..running()
        };
        assert_eq!(step(&job(), &stopping(why), &lost), Step::KeepStopping);
    }
}

#[test]
fn leftovers_are_swept_only_if_the_job_may_be_stopped() {
    let left = Facts {
        lock_held: true,
        members: 2,
        ..exited(0, false)
    };
    // They may be about to end by themselves.
    assert_eq!(step(&job(), &run(), &left), Step::Watch(Note::Leftovers));
    let late = Facts {
        leftover_ms: 10_000,
        ..left
    };
    assert_eq!(step(&job(), &run(), &late), Step::SweepLeftovers);
    // Whoever survives that does not keep the job from ending.
    let stubborn = Facts {
        leftover_ms: 70_000,
        ..late.clone()
    };
    assert!(verdict(&job(), &run(), &stubborn).left_behind);
}

#[test]
fn the_job_ends_with_its_command_whatever_is_left_and_not_stopped() {
    let left = Facts {
        lock_held: true,
        members: 2,
        leftover_ms: 10_000,
        ..exited(3, false)
    };
    let used = Facts {
        left_alone: 1,
        ..left.clone()
    };
    let nobody_knows_who = Facts {
        members: 0,
        ..left.clone()
    };
    let only_used = Facts {
        lock_held: false,
        members: 0,
        ..used.clone()
    };
    let once = Job {
        can_stop: false,
        ..job()
    };
    let gpu = Job {
        uses_gpu: true,
        ..job()
    };
    for (job, facts) in [
        (&job(), &used),
        (&job(), &only_used),
        (&job(), &nobody_knows_who),
        (&once, &left),
        (&gpu, &left),
    ] {
        let v = verdict(job, &run(), facts);
        assert_eq!(
            (v.state, v.exit_code, v.left_behind),
            (State::Failed, Some(3), true)
        );
        let early = Facts {
            leftover_ms: 9_999,
            ..facts.clone()
        };
        assert_eq!(step(job, &run(), &early), Step::Watch(Note::Leftovers));
        // Without a result it is not even certain that the command has ended.
        let lost = Facts {
            result: Paper::Missing,
            ..facts.clone()
        };
        assert_eq!(step(job, &run(), &lost), Step::Watch(Note::LostSupervisor));
        // Somebody wants it stopped: then it is not over before all are gone.
        let cancelled = stopping(StopWhy::Cancel);
        assert_eq!(step(job, &cancelled, facts), Step::KeepStopping);
    }
}

#[test]
fn a_stray_does_not_delay_the_end_but_is_remembered() {
    let stray = |facts: Facts| Facts { strays: 1, ..facts };
    let v = verdict(&job(), &run(), &stray(exited(0, false)));
    assert_eq!((v.state, v.left_behind), (State::Succeeded, true));
    let v = verdict(&job(), &run(), &stray(started()));
    assert_eq!((v.state, v.left_behind), (State::Requeued, true));
    assert!(!verdict(&job(), &run(), &exited(0, false)).left_behind);
    // After a restart of the machine nothing can be left.
    let restarted = Facts {
        boot: RESTARTED,
        ..stray(started())
    };
    assert!(!verdict(&job(), &run(), &restarted).left_behind);
}

#[test]
fn a_result_of_its_own_counts_even_if_a_stop_was_requested() {
    for attempt in [run(), stopping(StopWhy::Memory), stopping(StopWhy::Cancel)] {
        let v = verdict(&job(), &attempt, &exited(0, false));
        assert_eq!(
            (v.state, v.exit_code, v.count),
            (State::Succeeded, Some(0), Count::Nothing)
        );
        let v = verdict(&job(), &attempt, &exited(7, false));
        assert_eq!((v.state, v.exit_code), (State::Failed, Some(7)));
        let v = verdict(&job(), &attempt, &killed(11, false));
        assert_eq!((v.state, v.signal), (State::Failed, Some(11)));
    }
    let v = verdict(&job(), &run(), &killed(9, false));
    assert_eq!(v.state, State::Failed);
    assert!(v.reason.contains("memory"), "{}", v.reason);
}

#[test]
fn a_result_survives_a_restart() {
    for boot in [RESTARTED, CRASHED] {
        let v = verdict(
            &job(),
            &run(),
            &Facts {
                boot,
                ..exited(0, false)
            },
        );
        assert_eq!(v.state, State::Succeeded);
        let v = verdict(
            &job(),
            &run(),
            &Facts {
                boot,
                ..exited(3, false)
            },
        );
        assert_eq!((v.state, v.exit_code), (State::Failed, Some(3)));
        // Killed by a signal just before the restart: the restart did it.
        let v = verdict(
            &job(),
            &run(),
            &Facts {
                boot,
                ..killed(15, false)
            },
        );
        assert_eq!(
            (v.state, v.count, v.signal),
            (State::Requeued, Count::Interruption, Some(15))
        );
    }
}

#[test]
fn a_stopped_run_ends_the_way_the_stop_was_meant() {
    // Whatever the exit code, and also when the result was lost.
    for facts in [
        exited(0, true),
        exited(1, true),
        killed(15, true),
        started(),
        ended(Ending::StoppedBeforeStart),
        ended(no_room()),
    ] {
        assert_eq!(
            verdict(&job(), &stopping(StopWhy::Cancel), &facts).state,
            State::Cancelled
        );
        assert_eq!(
            verdict(&job(), &stopping(StopWhy::OverLimit), &facts).state,
            State::GaveUp
        );
        let v = verdict(&job(), &stopping(StopWhy::Memory), &facts);
        assert_eq!((v.state, v.count), (State::Requeued, Count::MemoryStop));
        assert!(
            v.reason.starts_with("stopped because memory ran low, not"),
            "{}",
            v.reason
        );
        let mut told = stopping(StopWhy::Memory);
        told.stop.as_mut().unwrap().numbers = "5 MB were available".into();
        let once = Job {
            can_stop: false,
            ..job()
        };
        for job in [&job(), &once] {
            let said = verdict(job, &told, &facts).reason;
            assert!(said.contains("low (5 MB were available)"), "{said}");
        }
        assert_eq!(
            verdict(&once, &stopping(StopWhy::Memory), &facts).state,
            State::Interrupted
        );
        let third = Job {
            memory_stops: 2,
            ..job()
        };
        assert_eq!(
            verdict(&third, &stopping(StopWhy::Memory), &facts).state,
            State::GaveUp
        );
        for boot in [RESTARTED, CRASHED] {
            let facts = Facts {
                boot,
                ..facts.clone()
            };
            assert_eq!(
                verdict(&job(), &stopping(StopWhy::Cancel), &facts).state,
                State::Cancelled
            );
        }
    }
}

#[test]
fn what_needs_more_than_there_is_does_not_run_again() {
    let too_much = |run: Attempt| Attempt {
        peak_mb: 55_707,
        ..run
    };
    let enough = |run: Attempt| Attempt {
        peak_mb: 55_706,
        ..run
    };
    let again = |run: &Attempt, facts: &Facts| verdict(&job(), run, facts);
    for (run, facts) in [
        (stopping(StopWhy::Memory), killed(15, true)),
        (run(), started()),
    ] {
        let v = again(&too_much(run.clone()), &facts);
        assert_eq!(v.state, State::GaveUp);
        assert!(v.reason.contains("it used 54.4 GB"), "{}", v.reason);
        assert_eq!(again(&enough(run), &facts).state, State::Requeued);
    }
    // Whoever has done its work has done it.
    let v = again(&too_much(run()), &exited(0, false));
    assert_eq!(v.state, State::Succeeded);
}

#[test]
fn over_its_own_limit_means_giving_up_and_says_how_much() {
    let limited = Job {
        stop_mb: Some(1_250),
        ..job()
    };
    let run = Attempt {
        peak_mb: 1_300,
        ..stopping(StopWhy::OverLimit)
    };
    let v = verdict(&limited, &run, &killed(15, true));
    assert_eq!((v.state, v.count), (State::GaveUp, Count::Nothing));
    assert!(v.reason.contains("1.3 GB") && v.reason.contains("1.2 GB"));
}

fn no_room() -> Ending {
    Ending::NoRoom {
        why: "Resource temporarily unavailable".into(),
    }
}

#[test]
fn without_room_for_its_command_a_run_does_not_count() {
    // Also if it must not run twice: it has not even run once.
    for can_stop in [true, false] {
        let job = Job { can_stop, ..job() };
        let v = verdict(&job, &run(), &ended(no_room()));
        assert_eq!((v.state, v.count), (State::Requeued, Count::Nothing));
        assert_eq!(v.phase, Phase::Void);
        assert!(v.reason.contains("no room"), "{}", v.reason);
    }
}

#[test]
fn stopped_by_someone_else_is_an_interruption() {
    for facts in [
        exited(0, true),
        killed(15, true),
        ended(Ending::StoppedBeforeStart),
    ] {
        let v = verdict(&job(), &run(), &facts);
        assert_eq!((v.state, v.count), (State::Requeued, Count::Interruption));
    }
}

#[test]
fn an_interrupted_run_is_repeated_only_when_that_is_safe() {
    for lost in [
        started(),
        Facts {
            result: Paper::Unreadable,
            ..started()
        },
        nothing(),
    ] {
        let v = verdict(&job(), &run(), &lost);
        assert_eq!((v.state, v.count), (State::Requeued, Count::Interruption));
        let v = verdict(
            &Job {
                can_stop: false,
                ..job()
            },
            &run(),
            &lost,
        );
        assert_eq!(
            (v.state, v.count),
            (State::Interrupted, Count::Interruption)
        );
        let third = Job {
            interruptions: 2,
            ..job()
        };
        assert_eq!(verdict(&third, &run(), &lost).state, State::Interrupted);

        let gpu = Job {
            uses_gpu: true,
            ..job()
        };
        for (boot, state) in [
            (Boot::Same, State::Requeued),
            (RESTARTED, State::Requeued),
            (CRASHED, State::Interrupted),
        ] {
            let facts = Facts {
                boot,
                ..lost.clone()
            };
            assert_eq!(verdict(&gpu, &run(), &facts).state, state, "{boot:?}");
        }
    }
}

#[test]
fn a_command_that_cannot_start_fails_at_once() {
    let facts = ended(Ending::NotStarted {
        why: "not found".into(),
    });
    let v = verdict(&job(), &run(), &facts);
    assert_eq!(
        (v.state, v.count, v.exit_code),
        (State::Failed, Count::Nothing, None)
    );
    assert!(v.reason.contains("not found"));
}

#[test]
fn a_run_that_came_and_went_between_two_looks_is_recorded_as_started() {
    let starting = attempt(Phase::Starting);
    let cancelled = Attempt {
        stop: Some(stop(StopWhy::Cancel)),
        ..starting.clone()
    };
    for facts in [
        started(),
        exited(0, false),
        exited(1, false),
        killed(15, true),
    ] {
        for boot in [Boot::Same, RESTARTED, CRASHED] {
            let facts = Facts {
                boot,
                ..facts.clone()
            };
            assert_eq!(step(&job(), &starting, &facts), Step::Began);
            assert_eq!(step(&job(), &cancelled, &facts), Step::Began);
        }
    }
}

/// Try every combination of facts and check what must hold for all of them.
#[test]
fn no_combination_of_facts_breaks_the_promises() {
    let bools = [false, true];
    let results = [
        Paper::Missing,
        Paper::Unreadable,
        Paper::Read(Ending::StoppedBeforeStart),
        Paper::Read(Ending::NotStarted { why: String::new() }),
        Paper::Read(Ending::Exited {
            code: 0,
            after_stop: false,
        }),
        Paper::Read(Ending::Exited {
            code: 0,
            after_stop: true,
        }),
        Paper::Read(Ending::Exited {
            code: 1,
            after_stop: false,
        }),
        Paper::Read(Ending::Signalled {
            signal: 15,
            after_stop: true,
        }),
        Paper::Read(Ending::Signalled {
            signal: 9,
            after_stop: false,
        }),
    ];
    let stops = [
        None,
        Some(StopWhy::Memory),
        Some(StopWhy::OverLimit),
        Some(StopWhy::Cancel),
    ];
    let mut seen = 0;
    for bits in 0..8192u32 {
        let bit = |n: u32| bits & (1 << n) != 0;
        for boot in [Boot::Same, RESTARTED, CRASHED] {
            for start in [Paper::Missing, Paper::Unreadable, Paper::Read(())] {
                for result in &results {
                    for why in stops {
                        for old in bools {
                            let facts = Facts {
                                boot,
                                lock_held: bit(0),
                                supervisor_alive: bit(1),
                                members: usize::from(bit(2)),
                                left_alone: usize::from(bit(10)),
                                strays: usize::from(bit(12)),
                                had_members: bit(11),
                                start: start.clone(),
                                refused: bit(3),
                                result: result.clone(),
                                voided: bit(4),
                                start_excused: bit(5),
                                supervisor_failed: bit(6),
                                waited_ms: if old { 60_000 } else { 0 },
                                leftover_ms: if old { 60_000 } else { 0 },
                            };
                            let job = Job {
                                can_stop: bit(7),
                                uses_gpu: bit(8),
                                ..job()
                            };
                            let phase = if bit(9) {
                                Phase::Running
                            } else {
                                Phase::Starting
                            };
                            let attempt = Attempt {
                                stop: why.map(stop),
                                ..attempt(phase)
                            };
                            check(&job, &attempt, &facts, &step(&job, &attempt, &facts));
                            seen += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(seen, 8192 * 3 * 3 * 9 * 4 * 2);
}

fn check(job: &Job, attempt: &Attempt, facts: &Facts, step: &Step) {
    let alive = facts.boot == Boot::Same
        && (facts.lock_held || facts.supervisor_alive || facts.members + facts.left_alone > 0);
    let context = || format!("{job:?}\n{attempt:?}\n{facts:?}\n{step:?}");
    if alive && let Step::Conclude(verdict) = step {
        assert!(
            verdict.left_behind
                && attempt.stop.is_none()
                && attempt.phase == Phase::Running
                && !facts.supervisor_alive
                && matches!(facts.result, Paper::Read(_))
                && facts.leftover_ms > 0,
            "gave up on something alive\n{}",
            context()
        );
    }
    // The state machine has to accept whatever the rules decide.
    let mut job_then = job.clone();
    job_then.state = match (attempt.phase, &attempt.stop) {
        (Phase::Running, None) => State::Running,
        (Phase::Running, Some(_)) => State::Stopping,
        _ => State::Queued,
    };
    let mut attempt_then = attempt.clone();
    let accepted = match step {
        Step::Began => state::began(&mut job_then, &mut attempt_then, None, 0),
        Step::Conclude(verdict) => {
            state::conclude(&mut job_then, &mut attempt_then, verdict, 9, 0, 0)
        }
        _ => Ok(()),
    };
    assert_eq!(accepted, Ok(()), "{}", context());
    match step {
        Step::SweepLeftovers => {
            assert!(
                job.can_stop && !job.uses_gpu && facts.left_alone == 0,
                "touched a protected job\n{}",
                context()
            );
        }
        Step::KeepStopping => assert!(
            attempt.stop.is_some(),
            "stopped without a record\n{}",
            context()
        ),
        Step::Conclude(v) => {
            let again = matches!(v.state, State::Queued | State::Requeued);
            let ran = attempt.phase == Phase::Running || facts.start != Paper::Missing;
            if facts.boot == Boot::Same && (facts.strays > 0 && ran || alive) {
                assert!(
                    v.left_behind,
                    "nobody would know that something is left\n{}",
                    context()
                );
                assert!(
                    !again || state::begin(&mut job_then, "boot", 0, 0).is_err(),
                    "a second copy next to what is left of the first\n{}",
                    context()
                );
            }
            let own_result = matches!(
                &facts.result,
                Paper::Read(
                    Ending::Exited {
                        after_stop: false,
                        ..
                    } | Ending::Signalled {
                        after_stop: false,
                        ..
                    }
                )
            );
            let ran = attempt.phase == Phase::Running || facts.start != Paper::Missing;
            if v.state == State::Succeeded {
                assert!(
                    own_result && v.exit_code == Some(0),
                    "made up a success\n{}",
                    context()
                );
            }
            if v.state == State::Cancelled {
                assert!(
                    attempt
                        .stop
                        .as_ref()
                        .is_some_and(|s| s.why == StopWhy::Cancel),
                    "cancelled without being asked\n{}",
                    context()
                );
            }
            if v.state.is_waiting() && ran && !job.can_stop {
                panic!(
                    "would repeat a job that must not be repeated\n{}",
                    context()
                );
            }
            if v.phase == Phase::Void {
                assert!(!ran, "forgot that it ran\n{}", context());
                assert!(
                    facts.voided || facts.boot != Boot::Same,
                    "not withdrawn first\n{}",
                    context()
                );
            }
        }
        _ => {}
    }
}
