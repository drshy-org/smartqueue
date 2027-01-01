//! More of the same.

use super::*;

/// Something that a job has started and that is not to be stopped, for example
/// a service that has detached itself. It needs next to nothing.
fn leave_a_helper(life: &Life, id: JobId) {
    life.world(|w| {
        let ident = w.new_ident();
        let run = w.runs.iter_mut().rfind(|r| r.job == id).unwrap();
        run.members.push(Member {
            ident,
            main: false,
            holds_lock: false,
            stubborn: true,
            noticed: true,
            spared: true,
            stray: false,
            mb: 30,
            grows_to_mb: 30,
        });
    });
}

#[test]
fn calm_is_also_needed_if_the_scheduler_restarts_during_a_stop() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.pass(2);
    life.squeeze(5_000);
    life.until(20, is(1, Stopping));
    // The scheduler is gone for a moment, and somebody else gives memory back.
    life.sched = None;
    life.relax();
    let secs = life.until(60, |w| w.ledger[&1].job.last_attempt == 2);
    assert!(secs >= 28, "started again after {secs} seconds");
}

#[test]
fn who_ran_during_a_reload_is_compared_with_the_new_limit_as_well() {
    let mut life = quiet();
    life.submit(job("a", 45_000));
    life.pass(3);
    let mut rules = life.rules.clone();
    rules.reserve_mb = 25_000;
    life.ask(|s| s.set_rules(rules, None));
    life.pass(3);
    assert_eq!(life.states(), [Running]);
    // It is interrupted, and could never start again.
    life.world(|w| {
        w.runs[0].told = true;
        w.runs[0].told_by_others = true;
    });
    life.pass(24 * 3_600);
    let view = life.view(1);
    assert_eq!(
        view.entry.job.state,
        GaveUp,
        "asks for {} MB, jobs can have {} MB, alarms {:?}, and it says: {}",
        view.entry.job.ask_mb,
        65_536 - 25_000,
        life.alarms(),
        view.note
    );
}

#[test]
fn a_cancelled_job_does_not_keep_the_memory_that_it_has_given_back() {
    let mut life = quiet();
    life.submit(job("a", 40_000));
    life.pass(3);
    leave_a_helper(&life, 1);
    life.pass(3);
    life.ask(|s| s.cancel(1, "tests", true)).unwrap();
    life.pass(10);
    // Only the helper is left. Nothing else is on this machine.
    assert_eq!(life.world(|w| w.used_mb()), 30);
    life.submit(job("b", 30_000));
    life.pass(24 * 3_600);
    let view = life.view(2);
    assert_eq!(view.entry.job.state, Running, "{}", view.note);
}

#[test]
fn a_cancelled_gpu_job_does_not_keep_the_gpu_that_it_has_given_back() {
    let gpu = |name: &str| NewJob {
        uses_gpu: true,
        ..job(name, 10_000)
    };
    // The first one ends by itself, or somebody cancels it. Both leave the
    // same small helper behind.
    let mut states = Vec::new();
    for cancelled in [false, true] {
        let mut life = quiet();
        life.submit(gpu("a"));
        life.pass(3);
        leave_a_helper(&life, 1);
        if cancelled {
            life.ask(|s| s.cancel(1, "tests", true)).unwrap();
        } else {
            life.world(|w| w.done.insert(1));
        }
        life.pass(120);
        assert!(!life.world(|w| w.runs[0].members.iter().any(|m| m.main)));
        life.submit(gpu("b"));
        life.pass(24 * 3_600);
        let view = life.view(2);
        println!("cancelled: {cancelled}: {:?} {}", life.states(), view.note);
        states.push(view.entry.job.state);
    }
    assert_eq!(states, [Running, Running]);
}

#[test]
fn a_gpu_job_that_does_not_stop_is_not_forgotten_by_a_restart() {
    let mut life = quiet();
    let gpu = |name: &str| NewJob {
        uses_gpu: true,
        ..job(name, 2_000)
    };
    life.submit(gpu("a"));
    life.world(|w| w.deaf.insert(1));
    life.pass(3);
    life.ask(|s| s.cancel(1, "tests", false)).unwrap();
    life.pass(3_600);
    life.submit(gpu("b"));
    life.pass(600);
    assert_eq!(life.states(), [Stopping, Queued]);
    assert!(life.view(2).note.contains("until job 1 has stopped"));
    life.sched = None;
    life.pass(5);
    assert_eq!(life.states(), [Stopping, Queued], "after a restart");
}

#[test]
fn whoever_cannot_start_does_not_cost_its_submitter_the_turn() {
    // Why the first job of `a` cannot start: its last run has left something
    // behind, or GPU jobs are held until somebody says "go on".
    let mut turns = Vec::new();
    for gpu_held in [false, true] {
        let mut life = quiet();
        let by = |who: &str, name: String, need_mb| NewJob {
            submitted_by: who.into(),
            ..job(&name, need_mb)
        };
        let first = NewJob {
            uses_gpu: gpu_held,
            ..by("a", "a0".into(), 1_000)
        };
        life.submit(first);
        life.pass(3);
        if gpu_held {
            for _ in 0..2 {
                life.sched = None;
                life.world(World::reboot);
                life.pass(3);
                let _ = life.ask(|s| s.retry(1, Retry::default()));
                life.pass(3);
            }
            assert_eq!(life.alarms(), ["gpu_held"]);
        } else {
            leave_a_helper(&life, 1);
            life.world(|w| w.done.insert(1));
            life.pass(20);
            life.world(|w| w.done.remove(&1));
            life.world(|w| w.ledger.get_mut(&1).unwrap().job.state = Failed);
            life.sched = None;
            life.ask(|s| s.retry(1, Retry::default())).unwrap();
        }
        assert_eq!(life.states(), [Queued]);
        // Only one of these fits at a time. The one of `a` comes first.
        let mine = life.submit(by("a", "a1".into(), 40_000));
        for n in 0..12 {
            life.submit(by("b", format!("b{n}"), 40_000));
        }
        let mut before = 0;
        for _ in 0..13 {
            life.pass(3);
            let running: Vec<JobId> = life.world(|w| {
                let running = w.ledger.values().filter(|e| e.job.state == Running);
                running.map(|e| e.job.id).collect()
            });
            assert_eq!(running.len(), 1);
            if running == [mine] {
                break;
            }
            before += 1;
            // Each of them runs for twenty minutes.
            life.pass(1_200);
            life.world(|w| w.done.extend(&running));
        }
        println!("GPU held: {gpu_held}: {before} of `b` ran first");
        turns.push(before);
    }
    assert!(turns.iter().all(|&n| n <= 1), "{turns:?}");
}

#[test]
fn a_machine_that_is_full_of_processes_is_not_the_fault_of_the_jobs() {
    let mut life = quiet();
    life.world(|w| w.no_processes = true);
    for n in 0..40 {
        life.submit(job(&format!("j{n}"), 1_000));
    }
    life.pass(15);
    life.world(|w| w.no_processes = false);
    life.pass(60);
    let failed = life.states().iter().filter(|&&s| s == Failed).count();
    assert_eq!(failed, 0, "{}", life.view(1).entry.job.reason);
}

#[test]
fn waiting_for_calm_is_not_waiting_for_memory() {
    let mut life = quiet();
    let mut rules = life.rules.clone();
    rules.calm_second_ms = 1_200_000;
    life.ask(|s| s.set_rules(rules, None));
    life.submit(job("a", 30_000));
    for stops in 1..=2 {
        life.until(100, is(1, Running));
        life.squeeze(1_000);
        life.until(20, |w| w.ledger[&1].job.memory_stops == stops);
        life.relax();
    }
    life.submit(job("b", 30_000));
    life.until(100, is(2, Running));
    life.pass(1_200);
    let view = life.view(1);
    assert!(view.note.contains("are missing"), "{}", view.note);
    // Until now it could not have started anyway, so nothing is kept for it.
    assert_eq!(view.entry.job.line.mem_kept_ms, None);
}

#[test]
fn small_changes_do_not_keep_out_for_ever_whoever_was_stopped_twice() {
    let mut waited = Vec::new();
    for noise in [false, true] {
        let mut life = quiet();
        life.submit(job("a", 10_000));
        for stops in 1..=2 {
            life.until(100, is(1, Running));
            life.squeeze(1_000);
            life.until(20, |w| w.ledger[&1].job.memory_stops == stops);
            life.relax();
        }
        // From now on there is always enough to do: jobs of 5 GB that use
        // exactly that. Each runs for about eleven minutes.
        let more = |life: &mut Life, n: u64| {
            let id = life.submit(job(&format!("j{n}"), 5_000));
            life.world(|w| w.uses.insert(id, 5_000));
        };
        for n in 0..15 {
            more(&mut life, 10_000 + n);
        }
        let mut started = None;
        for minute in 0..3 * 60 {
            more(&mut life, minute);
            life.world(|w| {
                let mut running = w.ledger.values().filter(|e| e.job.state == Running);
                let old = running.find(|_| minute >= 3).map(|e| e.job.id);
                w.done.extend(old.filter(|&id| id != 1));
            });
            // Every fourth minute another program needs 1 GB for five seconds.
            if noise && minute % 4 == 0 {
                life.pass(30);
                life.world(|w| w.outside_mb = 1_000);
                life.pass(5);
                life.world(|w| w.outside_mb = 0);
                life.pass(25);
            } else {
                life.pass(60);
            }
            if life.world(|w| w.ledger[&1].job.last_attempt == 3) {
                started = Some(minute);
                break;
            }
        }
        let view = life.view(1);
        let finished = life.states().iter().filter(|&&s| s == Succeeded).count();
        println!(
            "noise: {noise}: started again after {started:?} minutes, {finished} later ones are done, alarms {:?}, note: {}",
            life.alarms(),
            view.note
        );
        waited.push(started);
    }
    assert!(waited.iter().all(Option::is_some), "{waited:?}");
}

#[test]
fn the_memory_that_two_jobs_may_have_left_behind_is_counted_once() {
    let mut life = quiet();
    life.ask(|s| s.set_gpu_limit(Some(52_000)));
    let gpu = |name: &str, need_mb| NewJob {
        uses_gpu: true,
        // Both keep their shares.
        sent_shares: Shares::from([("gpu".into(), 30)]),
        ..job(name, need_mb)
    };
    life.submit(gpu("a", 5_000));
    life.submit(gpu("b", 5_000));
    life.pass(3);
    // One process, and nobody saw which of the two had started it. So it is
    // on the list of both, see `assign_strays`.
    life.world(|w| {
        let ident = w.new_ident();
        for run in &mut w.runs {
            run.members.push(Member {
                ident: ident.clone(),
                main: false,
                holds_lock: false,
                stubborn: true,
                noticed: true,
                spared: false,
                stray: true,
                mb: 8_000,
                grows_to_mb: 8_000,
            });
        }
    });
    life.world(|w| w.done.extend([1, 2]));
    life.pass(20);
    assert_eq!(life.states(), [Succeeded, Succeeded]);
    // The GPU may use 41 GB. There are 8 in use, and this one needs 26.
    life.submit(gpu("c", 26_000));
    life.pass(24 * 3_600);
    let view = life.view(3);
    assert_eq!(view.entry.job.state, Running, "{}", view.note);
}

#[test]
fn a_job_that_fitted_and_was_interrupted_runs_again() {
    let mut life = quiet();
    // All other programs together need 8 GB, day and night.
    life.world(|w| w.outside_mb = 8_000);
    life.submit(job("a", 40_000));
    life.world(|w| w.uses.insert(1, 44_000));
    life.pass(600);
    assert_eq!(life.states(), [Running]);
    // There is room enough for what it uses, the reserve is untouched.
    assert!(life.world(|w| w.available_mb()) > RESERVE_MB);
    life.world(|w| {
        w.runs[0].told = true;
        w.runs[0].told_by_others = true;
    });
    life.pass(24 * 3_600);
    let view = life.view(1);
    assert_eq!(
        view.entry.job.state,
        Running,
        "nothing else runs, alarms {:?}, it asks for {} MB, reason: {}, note: {}",
        life.alarms(),
        view.entry.job.ask_mb,
        view.entry.job.reason,
        view.note
    );
}

/// Milliseconds until the first job has been told to stop.
fn told_after(life: &mut Life) -> u64 {
    let from = life.world(|w| w.now);
    for _ in 0..600 {
        if let Some(at) = life.world(|w| w.first_told_at) {
            return at - from;
        }
        life.pass(1);
    }
    panic!("nobody was ever told to stop");
}

/// `ledger_wait` promises two seconds.
#[test]
fn a_stop_does_not_wait_until_a_slow_disk_has_taken_it_down() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.pass(5);
    assert_eq!(life.states(), [Running]);
    life.squeeze(1_000);
    life.world(|w| {
        w.pressure = Some(4);
        w.slow_save_ms = 30_000;
    });
    let ms = told_after(&mut life);
    assert!(
        ms <= 3_000,
        "told to stop after {ms} ms, at critical pressure"
    );
}

#[test]
fn whoever_grows_is_not_written_down_before_somebody_is_stopped() {
    let mut life = quiet();
    for i in 0..10 {
        life.submit(job(&format!("j{i}"), 4_000));
    }
    life.pass(5);
    assert!(life.states().iter().all(|&s| s == Running));
    life.world(|w| {
        w.uses = (1..=10).map(|id| (id, 5_000)).collect();
        w.pressure = Some(4);
        w.slow_save_ms = 500;
    });
    let ms = told_after(&mut life);
    assert!(
        ms <= 3_000,
        "told to stop after {ms} ms, at critical pressure"
    );
}

#[test]
fn an_alarm_ends_although_the_last_job_has_ended() {
    let mut life = quiet();
    life.submit(NewJob {
        can_stop: false,
        ..job("a", 10_000)
    });
    life.pass(2);
    life.squeeze(1_000);
    life.pass(20);
    assert_eq!(life.alarms(), ["nobody_to_stop"]);
    // It was the one that took all of it.
    life.world(|w| w.done.insert(1));
    life.until(10, is(1, Succeeded));
    life.relax();
    life.pass(3_600);
    let list = life.ask(|s| s.list(None, None)).unwrap();
    assert!(list.alarms.is_empty(), "an hour later: {:?}", list.alarms);
}

#[test]
fn whoever_asks_hears_of_a_full_disk_although_nothing_is_to_be_done() {
    let mut life = quiet();
    life.pass(60);
    life.world(|w| w.free_disk_mb = 0);
    life.pass(60);
    assert!(
        life.alarms().is_empty(),
        "nobody looks while there is no job"
    );
    let kinds = |alarms: Vec<crate::ports::Alarm>| -> Vec<String> {
        alarms.into_iter().map(|a| a.kind).collect()
    };
    let list = life.ask(|s| s.list(None, None)).unwrap();
    assert_eq!(kinds(list.alarms), ["disk_low"]);
    let machine = life.ask(|s| s.machine());
    assert_eq!(kinds(machine.alarms), ["disk_low"]);
    life.world(|w| w.free_disk_mb = 500_000);
    life.pass(60);
    let machine = life.ask(|s| s.machine());
    assert!(machine.alarms.is_empty(), "{:?}", machine.alarms);
}
