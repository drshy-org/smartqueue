//! The same machine, but nothing happens by chance. One situation at a time,
//! with the numbers of a machine that has 64 GB.

use super::*;
use crate::core::order::RULES;
use crate::sched::{Retry, View};

const RESERVE_MB: u64 = 9_830;
const MOST_MB: u64 = 55_706;

fn quiet() -> Life {
    let mut life = Life::new(1);
    life.rules = Rules::for_machine(65_536, 1_000_000);
    life.world(|w| {
        w.scripted = true;
        w.faults = false;
        w.total_mb = 65_536;
        w.now = 1_000_000;
    });
    life
}

fn job(name: &str, need_mb: u64) -> NewJob {
    NewJob {
        need_mb,
        ..new_job(name)
    }
}

impl Life {
    fn ask<T>(&mut self, work: impl FnOnce(&mut Sched) -> T) -> T {
        self.with(work).expect("nobody dies here")
    }

    fn submit(&mut self, new: NewJob) -> JobId {
        self.try_submit(new).unwrap().entry.job.id
    }

    fn try_submit(&mut self, new: NewJob) -> Result<View, Refusal> {
        self.ask(|s| s.submit(new, Box::new(|_, _, _| Ok(()))))
    }

    /// Let time go by, with a look as often as the scheduler wants one.
    fn pass(&mut self, secs: u64) {
        let until = self.world(|w| w.now) + secs * 1_000;
        loop {
            let rest_ms = self.ask(|s| {
                let pace = s.tick();
                s.rest_ms(pace)
            });
            let now = self.world(|w| w.now);
            if now >= until {
                return;
            }
            let step = rest_ms.unwrap_or(1_000).min(until - now);
            self.world(|w| {
                w.now += step;
                w.step_everyone();
            });
        }
    }

    /// Seconds until it is so.
    fn until(&mut self, most_secs: u64, what: impl Fn(&World) -> bool) -> u64 {
        for secs in 0..most_secs {
            if self.world(|w| what(w)) {
                return secs;
            }
            self.pass(1);
        }
        panic!("it never happened: {:#?}", self.world(|w| w.ledger.clone()));
    }

    fn view(&mut self, id: JobId) -> View {
        self.ask(|s| s.view(id)).unwrap()
    }

    fn states(&self) -> Vec<State> {
        self.world(|w| w.ledger.values().map(|e| e.job.state).collect())
    }

    fn alarms(&self) -> Vec<String> {
        self.world(|w| w.alarms.iter().map(|a| a.kind.clone()).collect())
    }

    /// Other programs leave only so much, and macOS warns.
    fn squeeze(&self, available_mb: u64) {
        self.world(|w| {
            w.outside_mb = w.total_mb - w.used_mb() - available_mb;
            w.pressure = Some(2);
        });
    }

    fn relax(&self) {
        self.world(|w| {
            w.outside_mb = 0;
            w.pressure = None;
        });
    }
}

fn is(id: JobId, state: State) -> impl Fn(&World) -> bool {
    move |w| w.ledger[&id].job.state == state
}

use State::*;

#[test]
fn jobs_start_while_there_is_room_and_then_wait() {
    let mut life = quiet();
    life.world(|w| w.outside_mb = 20_000);
    let ids: Vec<_> = (0..3)
        .map(|i| life.submit(job(&format!("j{i}"), 15_000)))
        .collect();
    life.pass(5);
    // They use only half of it so far. The rest is spoken for all the same.
    assert_eq!(life.states(), [Running, Running, Queued]);
    let view = life.view(ids[2]);
    assert_eq!((view.ahead, view.short_mb), (Some(0), Some(9_294)));
    assert!(
        view.note.contains("9.1 GB of memory are missing"),
        "{view:?}"
    );
    life.world(|w| w.done.insert(ids[0]));
    life.pass(3);
    assert_eq!(life.states(), [Succeeded, Running, Running]);
}

#[test]
fn the_answer_says_at_once_what_a_job_waits_for() {
    let mut life = quiet();
    life.world(|w| w.outside_mb = 40_000);
    let first = life.try_submit(job("a", 15_000)).unwrap();
    assert_eq!((first.ahead, first.short_mb), (Some(0), None));
    let second = life.try_submit(job("b", 15_000)).unwrap();
    assert_eq!(second.ahead, Some(1));
    life.pass(2);
    let third = life.try_submit(job("c", 40_000)).unwrap();
    assert_eq!(third.ahead, Some(1));
    // It is not refused: one day the other programs may be gone.
    assert!(third.note.contains("other programs"), "{}", third.note);
}

#[test]
fn if_memory_runs_out_the_last_to_start_makes_room_and_runs_again() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.pass(2);
    life.submit(job("b", 10_000));
    life.pass(2);
    assert_eq!(life.states(), [Running, Running]);
    life.squeeze(5_000);
    let secs = life.until(20, is(2, Stopping));
    assert!((4..=8).contains(&secs), "stopped after {secs} seconds");
    life.until(10, is(2, Requeued));
    let entry = life.world(|w| w.ledger[&2].clone());
    let stop = entry.attempt.unwrap().stop.unwrap();
    assert_eq!((stop.why, stop.grace_secs), (StopWhy::Memory, 10));
    assert!(stop.numbers.contains("4.9 GB"), "{}", stop.numbers);
    // Those are the numbers that everybody is told, although it has given back
    // its memory by now.
    let said = &entry.job.reason;
    assert!(said.contains(&stop.numbers), "{said}");
    let note = life.view(2).note;
    assert!(
        !note.contains("available") || note.contains("4.9 GB available"),
        "{note}"
    );
    // Its place in line is still the old one, and nobody else is stopped as
    // long as that has helped.
    assert_eq!((entry.job.memory_stops, entry.job.line.number), (1, 2));
    life.relax();
    let secs = life.until(60, |w| w.ledger[&2].job.last_attempt == 2);
    assert!(
        (28..=33).contains(&secs),
        "started again after {secs} seconds"
    );
    life.pass(2);
    assert_eq!(life.states(), [Running, Running]);
}

#[test]
fn if_one_is_not_enough_the_next_one_is_stopped_after_a_while() {
    let mut life = quiet();
    for name in ["a", "b", "c"] {
        life.submit(job(name, 5_000));
        life.pass(2);
    }
    life.squeeze(1_000);
    life.until(20, is(3, Requeued));
    assert_eq!(life.states(), [Running, Running, Requeued]);
    life.squeeze(1_000);
    let secs = life.until(40, is(2, Stopping));
    // 10 seconds for the memory to come back, then 5 readings.
    assert!((13..=18).contains(&secs), "{secs} seconds");
}

#[test]
fn who_is_stopped_three_times_is_given_up() {
    let mut life = quiet();
    life.submit(job("a", 5_000));
    for stops in 1..=3 {
        life.until(400, is(1, Running));
        life.squeeze(1_000);
        life.until(20, |w| w.ledger[&1].job.memory_stops == stops);
        life.relax();
        if stops == 2 {
            life.pass(60);
            assert_eq!(life.states(), [Requeued]);
            assert!(life.view(1).note.contains("stopped twice"));
        }
    }
    life.pass(600);
    assert_eq!(life.states(), [GaveUp]);
}

#[test]
fn who_needs_more_than_it_said_asks_for_more_the_next_time() {
    let mut life = quiet();
    life.submit(job("a", 5_000));
    life.world(|w| w.uses.insert(1, 8_000));
    life.pass(3);
    let run = life.world(|w| w.ledger[&1].attempt.clone().unwrap());
    assert_eq!(
        (run.asked_mb, run.held_mb, run.peak_mb),
        (5_000, 8_800, 8_000)
    );
    life.squeeze(1_000);
    life.until(20, is(1, Requeued));
    let entry = life.world(|w| w.ledger[&1].job.clone());
    assert_eq!((entry.need_mb, entry.ask_mb), (5_000, 8_800));
}

#[test]
fn who_needs_more_than_there_is_does_not_try_again() {
    let mut life = quiet();
    life.submit(job("a", 5_000));
    life.world(|w| w.uses.insert(1, 60_000));
    life.world(|w| w.pressure = Some(2));
    life.until(20, is(1, GaveUp));
    let reason = life.view(1).entry.job.reason;
    assert!(
        reason.contains("58.6 GB") && reason.contains("54.4 GB"),
        "{reason}"
    );
}

#[test]
fn a_limit_of_its_own_counts_even_if_there_is_room() {
    let mut life = quiet();
    let limited = NewJob {
        stop_mb: Some(6_000),
        uses_gpu: true,
        ..job("a", 5_000)
    };
    life.submit(limited);
    life.world(|w| w.uses.insert(1, 6_000));
    life.pass(5);
    assert_eq!(life.states(), [Running], "exactly the limit is not over it");
    life.world(|w| w.uses.insert(1, 6_001));
    let secs = life.until(5, is(1, GaveUp));
    assert!(secs <= 2, "{secs}");
    let entry = life.world(|w| w.ledger[&1].clone());
    assert!(entry.job.reason.contains("5.9 GB"), "{}", entry.job.reason);
    let stop = entry.attempt.unwrap().stop.unwrap();
    assert!(!stop.force, "it is only asked to end");
    life.pass(300);
    assert_eq!(life.states(), [GaveUp], "and does not run again by itself");

    // With a higher limit it may.
    let wish = Retry {
        seen: Some(1),
        need_mb: Some(7_000),
        ..Retry::default()
    };
    let below = life.ask(|s| s.retry(1, wish.clone())).unwrap_err();
    assert!(matches!(below, Refusal::BadValue(_)));
    let wish = Retry {
        stop_mb: Some(9_000),
        ..wish
    };
    life.ask(|s| s.retry(1, wish.clone())).unwrap();
    life.pass(3);
    assert_eq!(life.states(), [Running]);
    // The answer was lost, so somebody asks again. There is a newer run now.
    let view = life.ask(|s| s.retry(1, wish.clone())).unwrap();
    assert_eq!(view.entry.job.last_attempt, 2);
    let blind = Retry { seen: None, ..wish };
    assert_eq!(
        life.ask(|s| s.retry(1, blind)).unwrap_err(),
        Refusal::NotFinished
    );
}

#[test]
fn gpu_jobs_are_not_stopped_and_that_is_said() {
    let mut life = quiet();
    let gpu = NewJob {
        uses_gpu: true,
        ..job("a", 10_000)
    };
    life.submit(gpu.clone());
    life.pass(2);
    life.squeeze(1_000);
    life.pass(60);
    assert_eq!(life.states(), [Running]);
    assert_eq!(life.alarms(), ["nobody_to_stop"]);
    life.relax();
    life.pass(10);
    assert!(life.alarms().is_empty());

    let mut rules = life.rules.clone();
    rules.gpu_auto_stop = true;
    life.ask(|s| s.set_rules(rules, None));
    life.world(|w| w.gpu_may_stop = true);
    life.squeeze(1_000);
    life.until(20, |w| w.ledger[&1].job.memory_stops == 1);
    let run = life.world(|w| w.ledger[&1].attempt.clone().unwrap());
    assert!(!run.stop.unwrap().force, "it is only asked to end");
}

#[test]
fn if_it_becomes_critical_there_is_less_time() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.world(|w| w.deaf.insert(1));
    life.pass(2);
    life.squeeze(5_000);
    life.until(20, is(1, Stopping));
    let grace = |w: &World| {
        let run = w.ledger[&1].attempt.as_ref().unwrap();
        run.stop.as_ref().unwrap().grace_secs
    };
    assert_eq!(life.world(|w| grace(w)), 10);
    life.world(|w| w.pressure = Some(4));
    life.until(3, |w| grace(w) == 3);
}

#[test]
fn if_the_ledger_cannot_be_written_memory_is_saved_all_the_same() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.pass(2);
    life.world(|w| w.disk_full = true);
    life.squeeze(1_000);
    let secs = life.until(20, |w| !w.runs[0].is_copy());
    assert!(secs <= 8, "{secs}");
    // Nobody could write down any of it.
    let run = life.world(|w| w.ledger[&1].attempt.clone().unwrap());
    assert_eq!((life.states(), run.stop), (vec![Running], None));
    assert!(life.ask(|s| s.view(1)).unwrap().entry.job.state == Stopping);
    let refused = life.try_submit(job("b", 100)).unwrap_err();
    assert!(matches!(refused, Refusal::CannotSave(_)));

    life.world(|w| w.disk_full = false);
    life.until(5, is(1, Requeued));
    assert_eq!(life.world(|w| w.ledger[&1].job.memory_stops), 1);
    life.relax();
    life.until(60, is(1, Running));
}

#[test]
fn nothing_starts_and_nothing_stops_if_memory_cannot_be_read() {
    let mut life = quiet();
    life.submit(job("a", 1_000));
    life.pass(2);
    life.world(|w| {
        w.memory_unreadable = true;
        w.pressure = Some(4);
    });
    life.submit(job("b", 1_000));
    life.pass(20);
    assert_eq!(life.states(), [Running, Queued]);
    assert_eq!(life.alarms(), ["memory_unreadable"]);
    assert!(life.view(2).note.contains("cannot be read"));
    life.world(|w| {
        w.memory_unreadable = false;
        w.pressure = None;
    });
    life.pass(3);
    assert_eq!(life.states(), [Running, Running]);
    assert!(life.alarms().is_empty());
}

#[test]
fn nothing_starts_while_the_disk_is_nearly_full() {
    let mut life = quiet();
    life.submit(job("a", 1_000));
    life.pass(2);
    life.world(|w| w.free_disk_mb = 40_000);
    life.pass(1);
    life.submit(job("b", 1_000));
    life.pass(5);
    assert_eq!(life.states(), [Running, Queued]);
    assert_eq!(life.alarms(), ["disk_low"]);
    life.world(|w| w.free_disk_mb = 50_000);
    life.pass(5);
    assert_eq!(life.states(), [Running, Running]);
}

#[test]
fn a_stop_that_nobody_here_has_asked_for_delays_new_starts() {
    let mut life = quiet();
    life.submit(job("a", 1_000));
    life.pass(2);
    life.world(|w| {
        w.runs[0].told = true;
        w.runs[0].told_by_others = true;
    });
    life.until(5, is(1, Requeued));
    let secs = life.until(60, is(1, Running));
    assert!((28..=32).contains(&secs), "{secs}");
}

#[test]
fn levels_and_turns_decide_who_is_next() {
    let mut life = quiet();
    // Only one of them fits at a time.
    let big = |name: &str, by: &str, level| NewJob {
        submitted_by: by.into(),
        level,
        ..job(name, 40_000)
    };
    life.submit(big("a1", "a", Level::Normal));
    life.pass(2);
    life.submit(big("a2", "a", Level::Normal));
    life.submit(big("a3", "a", Level::Normal));
    life.submit(big("b1", "b", Level::Normal));
    life.submit(big("c1", "c", Level::Low));
    life.submit(big("d1", "d", Level::High));
    life.ask(|s| s.set_level(3, Level::Urgent, "tests"))
        .unwrap();
    let mut order: Vec<JobId> = Vec::new();
    for _ in 0..6 {
        life.pass(2);
        let running: Vec<_> = life.world(|w| {
            let running = w.ledger.values().filter(|e| e.job.state == Running);
            running.map(|e| e.job.id).collect()
        });
        assert_eq!(running.len(), 1);
        order.extend(&running);
        life.world(|w| w.done.extend(&running));
    }
    assert_eq!(order, [1, 3, 6, 2, 4, 5]);
    let refused = life.ask(|s| s.set_level(1, Level::Low, "tests"));
    assert_eq!(refused.unwrap_err(), Refusal::AlreadyFinished);
}

#[test]
fn a_big_job_is_not_passed_forever() {
    let mut life = quiet();
    life.submit(job("first", 20_000));
    life.pass(2);
    let big = life.submit(job("big", 40_000));
    for i in 0..13 {
        life.submit(job(&format!("s{i}"), 2_000));
        life.pass(1);
    }
    // From the fifth that passes it on, all new ones together have to fit next
    // to it. That is seven, although there is room for the eighth.
    let view = life.view(big);
    assert_eq!(view.entry.job.line.passed_over, 11);
    let written = life.world(|w| w.ledger[&big].job.line.passed_over);
    assert_eq!(written, 10, "from five on, not every single one is written");
    assert_eq!(view.after, [1, 3, 4, 5, 6]);
    let last = life.view(14);
    assert_eq!(last.entry.job.state, Queued);
    assert!(last.note.contains("kept free for job 2"), "{}", last.note);
    // Nothing of this is lost when the scheduler starts anew.
    life.sched = None;
    life.pass(2);
    assert_eq!(life.view(big).after, [1, 3, 4, 5, 6]);
    life.world(|w| w.done.extend([1, 3, 4, 5, 6]));
    life.pass(3);
    assert_eq!(life.view(big).entry.job.state, Running);
}

#[test]
fn gpu_jobs_have_places_and_crashes_cost_some() {
    let mut life = quiet();
    let gpu = |name: &str| NewJob {
        uses_gpu: true,
        ..job(name, 1_000)
    };
    let running = |life: &Life| {
        let states = life.states();
        states.iter().filter(|&&s| s == Running).count()
    };
    let crash = |life: &mut Life| {
        life.sched = None;
        life.world(World::reboot);
        life.pass(3);
    };
    for i in 0..3 {
        life.submit(gpu(&format!("a{i}")));
    }
    life.pass(3);
    assert_eq!(life.states(), [Running, Running, Queued]);
    let note = life.view(3).note;
    let short = "the GPU share is not enough: it takes 50, and 100 of 100 are taken (jobs 1, 2)";
    assert_eq!(note, short);
    crash(&mut life);
    assert_eq!(life.states(), [Interrupted, Interrupted, Running]);
    life.submit(gpu("b"));
    life.pass(3);
    assert_eq!(running(&life), 1, "one at a time after a crash");
    crash(&mut life);
    assert_eq!(life.states()[3], Queued, "no more after the second one");
    assert_eq!(life.alarms(), ["gpu_held"]);
    life.submit(job("other", 1_000));
    life.pass(60);
    assert_eq!(life.states()[3..], [Queued, Running]);
    assert!(life.ask(|s| s.gpu_resume(false, "tests")).unwrap());
    life.submit(gpu("c"));
    life.pass(3);
    assert_eq!(life.states()[3..], [Running, Running, Queued]);
    assert!(life.ask(|s| s.gpu_resume(true, "tests")).unwrap());
    life.pass(3);
    assert_eq!(life.states()[3..], [Running, Running, Running]);
    assert!(!life.ask(|s| s.gpu_resume(true, "tests")).unwrap());
}

#[test]
fn an_ordinary_restart_is_no_crash() {
    let mut life = quiet();
    life.submit(NewJob {
        uses_gpu: true,
        ..job("a", 1_000)
    });
    life.pass(3);
    life.ask(|s| s.shut_down()).unwrap();
    life.sched = None;
    life.world(World::reboot);
    life.pass(3);
    assert_eq!(life.states(), [Running]);
    assert_eq!(life.world(|w| w.ledger[&1].job.last_attempt), 2);
    let machine = life.ask(Scheduler::machine);
    assert_eq!((machine.gpu.slots, machine.gpu.running), (4, 1));
}

#[test]
fn whoever_runs_for_long_is_mentioned() {
    let mut life = quiet();
    life.submit(NewJob {
        remind_secs: Some(60),
        ..job("a", 1_000)
    });
    life.pass(58);
    assert!(life.alarms().is_empty());
    life.pass(5);
    assert_eq!(life.alarms(), ["remind"]);
    let since = life.world(|w| w.alarms[0].since);
    life.pass(12 * 3_600);
    assert_eq!(life.alarms(), ["long_run", "remind"]);
    assert_eq!(life.world(|w| w.alarms[1].since), since);
    // Each of them has begun once, and nothing was written over and over.
    assert_eq!(life.world(|w| w.seen.alarms), 2);
    assert_eq!(life.view(1).alarms.len(), 2);
    life.world(|w| w.done.insert(1));
    life.pass(3);
    assert!(life.alarms().is_empty());
}

#[test]
fn what_cannot_be_accepted_is_refused_at_once() {
    let mut life = quiet();
    let refused = |life: &mut Life, new| life.try_submit(new).unwrap_err();
    assert_eq!(
        refused(&mut life, job("a", MOST_MB + 1)),
        Refusal::TooLarge {
            need_mb: MOST_MB + 1,
            most_mb: MOST_MB
        }
    );
    let protected = NewJob {
        can_stop: false,
        stop_mb: Some(200),
        ..new_job("a")
    };
    assert!(matches!(
        refused(&mut life, protected),
        Refusal::BadValue(_)
    ));
    let mut rules = life.rules.clone();
    rules.max_unfinished = 2;
    life.ask(|s| s.set_rules(rules, None));
    let first = life.submit(job("a", MOST_MB));
    life.submit(job("b", 1));
    assert_eq!(refused(&mut life, job("c", 1)), Refusal::QueueFull(2));
    // Whoever only did not get the answer gets it now.
    assert_eq!(life.submit(job("a", MOST_MB)), first);
    let other = NewJob {
        level: Level::High,
        ..job("a", MOST_MB)
    };
    assert_eq!(refused(&mut life, other), Refusal::RequestIdConflict(first));
    // How long until a reminder is not part of the work.
    let same = NewJob {
        remind_secs: Some(5),
        ..job("a", MOST_MB)
    };
    assert_eq!(life.submit(same), first);
    assert_eq!(life.world(|w| w.ledger.len()), 2);
}

#[test]
fn other_rules_count_from_the_next_round() {
    let mut life = quiet();
    life.world(|w| w.outside_mb = 40_000);
    life.submit(job("a", 15_000));
    life.pass(2);
    life.submit(job("b", 50_000));
    life.submit(job("c", 12_000));
    life.pass(2);
    assert_eq!(life.states(), [Running, Queued, Queued]);
    let mut rules = life.rules.clone();
    rules.reserve_mb = 20_000;
    rules.order = vec![RULES[1]];
    life.ask(|s| s.set_rules(rules, None));
    life.pass(2);
    // Whoever runs is not asked again.
    assert_eq!(life.states(), [Running, GaveUp, Queued]);
    let reason = life.view(2).entry.job.reason;
    assert!(reason.contains("48.8 GB"), "{reason}");
}

#[test]
fn a_reserve_is_never_given_away() {
    let mut life = quiet();
    life.submit(job("a", MOST_MB));
    life.pass(2);
    assert_eq!(life.states(), [Running]);
    life.submit(job("b", 1));
    life.pass(5);
    assert_eq!(life.states(), [Running, Queued]);
    assert_eq!(life.view(2).short_mb, Some(1));
    let machine = life.ask(Scheduler::machine);
    assert_eq!(machine.reserve_mb, RESERVE_MB);
}

// ---------------------------------------------------------------- how stops can go wrong

fn on_gpu(name: &str, need_mb: u64) -> NewJob {
    NewJob {
        uses_gpu: true,
        ..job(name, need_mb)
    }
}

impl Life {
    /// Seconds from now until the supervisor of this run has been told to stop.
    fn until_told(&mut self, most_secs: u64, run: usize) -> u64 {
        let from = self.world(|w| w.now);
        self.until(most_secs, |w| w.runs[run].told);
        self.world(|w| w.now - from) / 1_000
    }
}

#[test]
fn a_restart_during_a_memory_stop_does_not_shorten_the_calm() {
    let calm = |restart: bool| {
        let mut life = quiet();
        life.submit(job("a", 10_000));
        life.submit(job("b", 10_000));
        life.pass(3);
        life.squeeze(5_000);
        life.until(30, is(2, Stopping));
        if restart {
            life.sched = None;
        }
        life.relax();
        life.until(120, |w| w.ledger[&2].job.last_attempt == 2)
    };
    let without = calm(false);
    assert!((29..=33).contains(&without), "{without}");
    let with = calm(true);
    assert!(with >= 29, "it was calm for only {with} seconds");
}

#[test]
fn a_restart_after_the_last_memory_stop_does_not_shorten_the_calm() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.world(|w| w.uses.insert(1, 60_000));
    life.pass(1);
    life.world(|w| w.pressure = Some(2));
    life.until(30, is(1, GaveUp));
    life.sched = None;
    life.relax();
    life.submit(job("b", 10_000));
    let secs = life.until(120, |w| w.ledger[&2].job.last_attempt == 1);
    assert!(secs >= 29, "it was calm for only {secs} seconds");
}

#[test]
fn a_limit_of_its_own_counts_even_if_the_ledger_cannot_be_written() {
    let mut life = quiet();
    life.submit(NewJob {
        stop_mb: Some(6_000),
        ..on_gpu("a", 5_000)
    });
    life.pass(3);
    // It fills the memory, and what macOS moves to the disk fills the disk.
    life.world(|w| {
        w.uses.insert(1, 64_000);
        w.pressure = Some(4);
        w.disk_full = true;
    });
    life.pass(60);
    assert!(
        life.world(|w| w.runs[0].told),
        "critical for a minute, far over its own limit, and nobody asks it to end"
    );
}

#[test]
fn a_slow_disk_does_not_delay_a_stop() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.pass(3);
    life.squeeze(5_000);
    let usual = life.until_told(30, 0);
    assert!(usual <= 8, "{usual}");

    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.pass(3);
    life.world(|w| w.slow_save_ms = 30_000);
    life.squeeze(5_000);
    let secs = life.until_told(120, 0);
    let most = usual + life.rules.ledger_wait_ms / 1_000 + 1;
    assert!(secs <= most, "{secs} seconds instead of {most}");
}

#[test]
fn a_request_to_stop_that_did_not_get_through_is_repeated() {
    let mut life = quiet();
    life.submit(on_gpu("a", 5_000));
    life.pass(3);
    life.world(|w| w.lost_signals = 1);
    life.ask(|s| s.cancel(1, "tests", false)).unwrap();
    life.pass(120);
    // Whoever has cancelled it sees that it is still there, and asks again.
    life.ask(|s| s.cancel(1, "tests", false)).unwrap();
    life.pass(120);
    assert!(life.world(|w| w.runs[0].told), "it was never asked to end");
}

#[test]
fn whoever_has_no_process_left_is_not_stopped_to_save_memory() {
    let mut life = quiet();
    life.submit(job("a", 20_000));
    life.pass(3);
    life.submit(job("b", 10_000));
    life.pass(3);
    // The command of b has ended. Only its result cannot be written yet.
    life.world(|w| {
        w.disk_full = true;
        w.done.insert(2);
    });
    life.pass(3);
    assert!(life.world(|w| w.runs[1].members.is_empty()));
    life.squeeze(3_000);
    let secs = life.until(200, |w| w.runs[0].told);
    assert!(
        secs <= 8,
        "the only one that uses memory goes on for {secs} seconds"
    );
}

#[test]
fn whoever_has_gone_is_not_waited_for_because_its_result_is_not_written() {
    let mut life = quiet();
    life.submit(job("a", 20_000));
    life.pass(3);
    life.submit(job("b", 10_000));
    life.pass(3);
    life.world(|w| w.disk_full = true);
    life.squeeze(3_000);
    life.until(20, |w| w.runs[1].told);
    life.until(5, |w| w.runs[1].members.is_empty());
    life.squeeze(3_000);
    let secs = life.until(200, |w| w.runs[0].told);
    let most = life.rules.settle_ms / 1_000 + 8;
    assert!(secs <= most, "{secs} seconds instead of {most}");
}

/// The command starts a small service that others may use, such as a compile
/// cache. That one is never stopped.
fn starts_a_service(life: &Life, run: usize) {
    life.world(|w| {
        let ident = w.new_ident();
        w.runs[run].members.push(Member {
            ident,
            main: false,
            holds_lock: false,
            stubborn: false,
            noticed: true,
            spared: true,
            stray: false,
            mb: 10,
            grows_to_mb: 10,
        });
        let job = w.runs[run].job;
        w.uses.insert(job, 10);
    });
}

#[test]
fn a_cancelled_job_that_leaves_a_service_does_not_close_the_gpu() {
    for cancelled in [false, true] {
        let mut life = quiet();
        life.submit(on_gpu("a", 5_000));
        life.pass(3);
        starts_a_service(&life, 0);
        life.pass(3);
        if cancelled {
            life.ask(|s| s.cancel(1, "tests", false)).unwrap();
        } else {
            life.world(|w| w.done.insert(1));
        }
        life.pass(120);
        life.submit(on_gpu("b", 5_000));
        life.pass(600);
        let state = life.states()[1];
        assert_eq!(state, Running, "cancelled: {cancelled}, {:?}", life.view(2));
    }
}

#[test]
fn a_cancelled_job_that_leaves_a_service_gives_its_memory_back() {
    for cancelled in [false, true] {
        let mut life = quiet();
        life.submit(job("a", 40_000));
        life.pass(3);
        starts_a_service(&life, 0);
        life.pass(3);
        if cancelled {
            life.ask(|s| s.cancel(1, "tests", true)).unwrap();
        } else {
            life.world(|w| w.done.insert(1));
        }
        life.pass(120);
        life.submit(job("b", 40_000));
        life.pass(600);
        let state = life.states()[1];
        assert_eq!(state, Running, "cancelled: {cancelled}, {:?}", life.view(2));
    }
}

#[test]
fn whoever_ignores_its_own_limit_is_not_spared_when_memory_runs_out() {
    let mut life = quiet();
    life.submit(NewJob {
        stop_mb: Some(6_000),
        ..job("greedy", 5_000)
    });
    life.world(|w| w.deaf.insert(1));
    life.submit(job("b", 5_000));
    life.submit(job("c", 5_000));
    life.pass(3);
    life.world(|w| w.uses.insert(1, 50_000));
    life.until(5, is(1, Stopping));
    life.pass(5);
    life.squeeze(2_000);
    life.pass(300);
    let there: Vec<_> = life.world(|w| w.runs.iter().map(Run::is_copy).collect());
    assert!(!there[0], "it goes on, and the others are gone: {there:?}");
}

#[test]
fn a_job_that_does_not_go_does_not_silence_the_warning_about_memory() {
    for cancelled in [false, true] {
        let mut life = quiet();
        life.submit(on_gpu("a", 5_000));
        life.submit(on_gpu("b", 5_000));
        life.world(|w| w.deaf.insert(1));
        life.pass(3);
        if cancelled {
            life.ask(|s| s.cancel(1, "tests", false)).unwrap();
        }
        life.pass(90);
        life.squeeze(1_000);
        life.pass(120);
        let alarms = life.alarms();
        assert!(
            alarms.iter().any(|kind| kind == "nobody_to_stop"),
            "cancelled: {cancelled}, red for two minutes, nobody may be stopped: {alarms:?}"
        );
    }
}

/// As long as macOS does not say how much the GPU may use, GPU jobs run one at
/// a time. Whoever asks has to hear that number, not the usual one.
#[test]
fn the_machine_says_how_many_gpu_jobs_really_may_run() {
    let mut life = quiet();
    life.ask(|s| s.set_gpu_limit(None));
    let ids: Vec<_> = ["a", "b"]
        .map(|name| {
            life.submit(NewJob {
                uses_gpu: true,
                ..job(name, 2_000)
            })
        })
        .into();
    life.pass(5);
    assert_eq!(life.states(), [Running, Queued]);
    let note = life.view(ids[1]).note;
    assert!(note.contains("only one job may be on the GPU"), "{note}");
    let gpu = life.ask(Scheduler::machine).gpu;
    assert_eq!(gpu.slots, 1, "{gpu:?}");
}

#[path = "gpu_tests.rs"]
mod gpu_tests;
#[path = "ledger_tests.rs"]
mod ledger_tests;
#[path = "more_tests.rs"]
mod more_tests;
#[path = "restart_tests.rs"]
mod restart_tests;
#[path = "share_tests.rs"]
mod share_tests;
#[path = "start_tests.rs"]
mod start_tests;

#[test]
fn the_most_that_a_run_has_used_outlives_the_scheduler() {
    let end = |crash: bool| {
        let mut life = quiet();
        life.submit(job("a", 16_000));
        life.world(|w| w.uses.insert(1, 2_000));
        life.pass(5);
        life.world(|w| w.uses.insert(1, 10_000));
        life.pass(1);
        if crash {
            life.sched = None;
        }
        life.world(|w| w.uses.insert(1, 3_000));
        life.pass(3);
        life.world(|w| w.done.insert(1));
        life.until(10, is(1, Succeeded));
        let run = life.world(|w| w.ledger[&1].attempt.clone()).unwrap();
        (run.peak_mb, run.partly_seen)
    };
    assert_eq!(end(false), (10_000, false));
    assert_eq!(end(true), (10_000, true));
}

#[test]
fn a_rise_is_not_written_down_every_second() {
    let mut life = quiet();
    life.submit(job("a", 16_000));
    life.world(|w| w.uses.insert(1, 100));
    life.pass(3);
    let before = life.world(|w| w.counts.changes);
    for secs in 1..150 {
        life.world(|w| w.uses.insert(1, 100 * secs));
        life.pass(1);
    }
    // At every tenth of what it has asked for.
    let changes = life.world(|w| w.counts.changes) - before;
    assert!((8..=10).contains(&changes), "{changes}");
    // And what is left once a minute.
    life.world(|w| w.uses.insert(1, 15_100));
    life.pass(70);
    let run = life.world(|w| w.ledger[&1].attempt.clone()).unwrap();
    assert_eq!(run.peak_mb, 15_100);
    let changes = life.world(|w| w.counts.changes) - before;
    assert!((9..=12).contains(&changes), "{changes}");
}
