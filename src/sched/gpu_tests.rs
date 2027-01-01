//! GPU jobs over days: how many run at a time, how much memory they get, and
//! what becomes of that when the machine goes down.

use super::*;
use crate::config::{Machine as Known, parse, size_mb, whole_mb};

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;
/// Long enough for a run to begin and for another one to end.
const MOMENT: u64 = 5;

/// A size as people write it, in whole MB as a submission takes it.
fn mb(size: &str) -> u64 {
    whole_mb(size_mb(size, false).unwrap()).unwrap()
}

fn gpu(name: &str, size: &str) -> NewJob {
    NewJob {
        uses_gpu: true,
        ..job(name, mb(size))
    }
}

/// Two GPU jobs that do not say what they take are all that there is room for.
/// These are smaller.
fn quarter(name: &str, size: &str) -> NewJob {
    NewJob {
        sent_shares: Shares::from([("gpu".into(), 25)]),
        ..gpu(name, size)
    }
}

/// A machine with 64 GB, of which macOS lets the GPU use 52. The settings are
/// what stands in the file.
fn with_settings(text: &str) -> Life {
    let mut life = quiet();
    let machine = Known {
        total_mb: 65_536,
        disk_mb: 1_000_000,
        gpu_limit_mb: Some(mb("52 GB")),
    };
    life.rules = parse(text, &machine).unwrap().rules;
    life.world(|w| {
        w.gpu_system_mb = Some(machine.gpu_limit_mb);
        w.wired_mb = mb("5 GB");
    });
    life
}

const FIXED: &str = "gpu_slots = 2\ngpu_mem_limit = \"38.4 GB\"";
const AUTOMATIC: &str = "";

/// What has happened while there was always enough to do.
#[derive(Debug, Default)]
struct Work {
    /// The most GPU jobs that ran at the same time.
    most: usize,
    /// For how many seconds none, one, two of them ran.
    secs: [u64; 8],
}

impl Life {
    /// How many commands of GPU jobs really run, whatever the ledger says.
    fn on_gpu(&self) -> usize {
        self.world(|w| {
            let running = w.runs.iter().filter(|r| !r.members.is_empty());
            running.filter(|r| w.ledger[&r.job].job.uses_gpu).count()
        })
    }

    /// Some GPU jobs of 5 GB and a quarter of the GPU always wait, and each of them runs for 50 minutes.
    /// That goes on for so long, or until so many run at the same time.
    fn work_until(&mut self, together: usize, most_secs: u64) -> Work {
        let mut work = Work::default();
        for _ in 0..most_secs {
            let waiting = self.world(|w| {
                // Nobody asks for the runs of finished jobs any more.
                let ledger = &w.ledger;
                w.runs.retain(|r| !ledger[&r.job].job.state.is_finished());
                let latest = || ledger.values().rev().take(40);
                let is_old = |a: &Attempt| a.is_active() && w.now >= a.began_ms + 3_000_000;
                let old = latest().filter(|e| e.attempt.as_ref().is_some_and(is_old));
                w.done.extend(old.map(|e| e.job.id));
                latest().filter(|e| e.job.state.is_waiting()).count()
            });
            for _ in waiting..3 {
                let number = self.world(|w| w.ledger.len());
                self.submit(quarter(&format!("work {number}"), "5 GB"));
            }
            self.pass(1);
            let now = self.on_gpu();
            work.most = work.most.max(now);
            work.secs[now] += 1;
            if now >= together {
                break;
            }
        }
        work
    }

    /// The most that ever ran together during that time.
    fn work(&mut self, secs: u64) -> usize {
        self.work_until(usize::MAX, secs).most
    }

    fn killed_at_once(&mut self) {
        self.sched = None;
    }

    /// The machine goes down, and nobody has ended the scheduler before that.
    fn crash(&mut self) {
        self.killed_at_once();
        self.world(World::reboot);
        self.pass(MOMENT);
    }

    /// Somebody ends it as launchd does, for an update of this program.
    fn ended_properly(&mut self) {
        self.ask(|s| s.shut_down()).unwrap();
        self.sched = None;
    }

    /// Somebody chooses "Restart".
    fn restart(&mut self) {
        self.ended_properly();
        self.world(World::reboot);
        self.pass(MOMENT);
    }

    fn update_macos(&mut self) {
        self.world(|w| w.os_build += ".1");
        self.restart();
    }

    /// Nobody looks for so long, as if the machine was asleep.
    fn skip(&mut self, secs: u64) {
        self.world(|w| w.now += secs * 1_000);
        self.pass(MOMENT);
    }

    /// The commands of these jobs are done.
    fn finish(&mut self, ids: &[JobId]) {
        self.world(|w| w.done.extend(ids));
        self.pass(MOMENT);
    }

    fn state(&self, id: JobId) -> State {
        self.world(|w| w.ledger[&id].job.state)
    }

    fn resume(&mut self, forget: bool) -> bool {
        self.ask(|s| s.gpu_resume(forget, "tests")).unwrap()
    }
}

// ---------------------------------------------------------------- how many at a time

#[test]
fn up_to_four_gpu_jobs_run_together_from_the_beginning() {
    let mut life = with_settings(AUTOMATIC);
    assert_eq!(life.work(MINUTE), 4);
    assert_eq!(life.work(3 * HOUR), 4);
    life.killed_at_once();
    assert_eq!(life.work(MINUTE), 4);
    life.restart();
    assert_eq!(life.work(MINUTE), 4);
}

#[test]
fn whoever_does_not_say_what_it_takes_of_the_gpu_takes_half() {
    let mut life = with_settings(AUTOMATIC);
    for n in 0..5 {
        life.submit(gpu(&format!("{n}"), "5 GB"));
    }
    life.pass(HOUR);
    assert_eq!(
        life.states(),
        [Running, Running, Queued, Queued, Queued],
        "however long it takes"
    );
    let note = life.view(3).note;
    assert!(note.contains("it takes 50, and 100 of 100"), "{note}");
    // One that takes little does not fit either, but 25 and 25 would.
    life.finish(&[1]);
    assert_eq!(life.states()[1..], [Running, Running, Queued, Queued]);
}

#[test]
fn four_gpu_jobs_that_bring_the_machine_down_are_never_four_again() {
    let mut life = with_settings(AUTOMATIC);
    assert_eq!(life.work(MINUTE), 4);
    life.pass(MOMENT);
    assert_eq!(life.on_gpu(), 4);
    life.crash();
    assert_eq!(life.work(3 * HOUR), 1);
    life.skip(DAY - 6 * HOUR - 4 * MOMENT);
    assert_eq!(life.work(3 * HOUR), 1, "one at a time for a day");
    assert_eq!(life.work_until(3, MINUTE).most, 3);
    assert_eq!(life.work(5 * HOUR), 3, "one less than it did not survive");
    life.killed_at_once();
    assert_eq!(life.work(2 * HOUR), 3);
    // Another macOS may have another driver.
    life.update_macos();
    assert_eq!(life.work(MINUTE), 4);
}

/// It has a share and does not compute, so it runs again after a crash like any
/// other job. But it was there.
#[test]
fn whoever_only_has_a_share_of_the_gpu_counts_when_the_machine_goes_down() {
    let mut life = with_settings(AUTOMATIC);
    let shares = NewJob {
        uses_gpu: false,
        ..quarter("shares", "1 GB")
    };
    life.submit(shares);
    life.submit(quarter("a", "5 GB"));
    life.submit(quarter("b", "5 GB"));
    life.pass(MINUTE);
    assert_eq!(life.states(), [Running; 3]);
    life.crash();
    assert_eq!(life.states(), [Running, Interrupted, Interrupted]);
    assert_eq!(life.work(MINUTE), 0, "it is the only one for a day");
    life.finish(&[1]);
    life.skip(DAY);
    assert_eq!(life.work(HOUR), 2, "one less than three");
}

// ---------------------------------------------------------------- after trouble

/// So many ran when the machine went down.
fn went_down_with(jobs: usize) -> Life {
    let mut life = with_settings(AUTOMATIC);
    for n in 0..jobs {
        life.submit(quarter(&format!("first {n}"), "5 GB"));
    }
    life.pass(MINUTE);
    assert_eq!(life.on_gpu(), jobs);
    life.crash();
    assert!(life.states().iter().all(|&s| s == Interrupted));
    life
}

#[test]
fn if_two_were_too_many_it_stays_at_one() {
    let mut life = went_down_with(2);
    assert_eq!(life.work(HOUR), 1);
    life.skip(DAY);
    assert_eq!(life.work(3 * HOUR), 1, "for good, not only for a day");
    assert!(!life.resume(false), "nothing is held");
    assert_eq!(life.work(HOUR), 1);
    // It was only the power.
    assert!(life.resume(true));
    assert_eq!(life.work(MOMENT), 4);
}

#[test]
fn a_crash_with_one_gpu_job_does_not_say_that_one_is_too_many() {
    let mut life = went_down_with(1);
    assert_eq!(life.work(HOUR), 1);
    life.skip(DAY - HOUR - 4 * MOMENT);
    assert_eq!(life.work(MOMENT), 1);
    assert_eq!(life.work_until(4, MINUTE).most, 4);
}

/// A reset does not have to wait for the day to be over either.
#[test]
fn a_reset_forgets_the_day_as_well() {
    for held in [false, true] {
        let mut life = went_down_with(2);
        if held {
            assert_eq!(life.work(MINUTE), 1);
            life.crash();
            assert_eq!(life.work(MINUTE), 0);
        }
        assert!(life.resume(true));
        assert_eq!(life.work(MOMENT), 4, "held: {held}");
        assert!(life.alarms().is_empty(), "{:?}", life.alarms());
        // And the next one is the first one again.
        life.crash();
        assert_eq!(life.work(MINUTE), 1, "held: {held}");
    }
}

#[test]
fn after_two_crashes_in_a_day_only_somebody_who_says_so_lets_gpu_jobs_start() {
    let mut life = went_down_with(1);
    life.skip(20 * HOUR);
    assert_eq!(life.work(MINUTE), 1);
    life.crash();
    assert_eq!(life.work(HOUR), 0);
    assert_eq!(life.alarms(), ["gpu_held"]);
    life.skip(30 * HOUR);
    assert_eq!(
        life.work(HOUR),
        0,
        "the day is over, and that is not enough"
    );
    life.killed_at_once();
    assert_eq!(life.work(MINUTE), 0);
    life.update_macos();
    assert_eq!(life.work(MINUTE), 0, "and neither is another macOS");
    assert_eq!(life.alarms(), ["gpu_held"]);
    assert!(life.resume(false));
    assert_eq!(life.work(MINUTE), 4);
    assert!(life.alarms().is_empty(), "{:?}", life.alarms());
}

#[test]
fn whoever_says_go_on_soon_after_a_crash_gets_one_at_a_time() {
    let mut life = went_down_with(1);
    assert_eq!(life.work(MINUTE), 1);
    life.crash();
    life.skip(10 * HOUR);
    assert!(life.resume(false));
    assert_eq!(life.work(HOUR), 1);
    life.skip(13 * HOUR);
    assert_eq!(life.work_until(4, 2 * HOUR).most, 4);
}

// ---------------------------------------------------------------- one crash after the other

#[test]
fn a_line_of_gpu_jobs_cannot_bring_the_machine_down_again_and_again() {
    let mut life = with_settings(AUTOMATIC);
    let on_gpu: Vec<_> = (0..20)
        .map(|n| life.submit(gpu(&format!("gpu {n}"), "5 GB")))
        .collect();
    let others: Vec<_> = (0..5)
        .map(|n| life.submit(job(&format!("other {n}"), 1_000)))
        .collect();
    let states = |life: &Life, ids: &[JobId]| -> Vec<State> {
        ids.iter().map(|&id| life.state(id)).collect()
    };
    life.pass(MINUTE);
    assert_eq!(life.on_gpu(), 2);
    assert_eq!(states(&life, &others), [Running; 5]);

    life.crash();
    assert_eq!(states(&life, &on_gpu[..2]), [Interrupted; 2]);
    assert_eq!(states(&life, &on_gpu[2..4]), [Running, Queued]);
    assert_eq!(states(&life, &others), [Running; 5], "they run again");
    life.pass(HOUR);
    assert_eq!(life.on_gpu(), 1);
    life.finish(&on_gpu[2..3]);
    assert_eq!(states(&life, &on_gpu[2..5]), [Succeeded, Running, Queued]);

    life.crash();
    let after = states(&life, &on_gpu);
    assert_eq!(
        after[..4],
        [Interrupted, Interrupted, Succeeded, Interrupted]
    );
    assert_eq!(after[4..], [Queued; 16]);
    assert_eq!(life.alarms(), ["gpu_held"]);
    assert_eq!(states(&life, &others), [Running; 5]);
    life.finish(&others);
    let late = life.submit(job("late", 1_000));
    // Whoever wants one of them once more puts it in line, and that is all.
    life.ask(|s| s.retry(on_gpu[0], Retry::default())).unwrap();
    life.pass(HOUR);
    life.skip(2 * DAY);
    life.pass(HOUR);
    assert_eq!((life.on_gpu(), life.state(late)), (0, Running));
    life.finish(&[late]);
    let view = life.view(on_gpu[0]);
    assert_eq!(view.entry.job.state, Queued);
    assert!(view.note.contains("gpu-resume"), "{}", view.note);

    assert!(life.resume(false));
    life.pass(MOMENT);
    assert_eq!(states(&life, &on_gpu[3..6]), [Interrupted, Running, Queued]);
    assert!(life.alarms().is_empty(), "{:?}", life.alarms());
    // All the others have their turn, the one that came back at the end.
    let mut order = Vec::new();
    for _ in 0..17 {
        assert_eq!(life.on_gpu(), 1);
        let running = on_gpu.iter().find(|&&id| life.state(id) == Running);
        let id = *running.unwrap();
        order.push(id);
        life.finish(&[id]);
    }
    assert_eq!(order, [&on_gpu[4..], &on_gpu[..1]].concat());
}

/// As long as its files cannot be read, nobody has written down that a run was
/// cut off. If it was stopped meanwhile to save memory, it would run again.
#[test]
fn a_run_that_a_crash_has_ended_is_not_stopped_to_save_memory() {
    let mut life = with_settings("gpu_auto_stop = true");
    life.world(|w| w.gpu_may_stop = true);
    let id = life.submit(gpu("a", "5 GB"));
    life.pass(MINUTE);
    life.world(|w| w.unreadable = true);
    life.crash();
    life.squeeze(1_000);
    life.pass(MINUTE);
    life.relax();
    life.world(|w| w.unreadable = false);
    life.pass(HOUR);
    let job = life.view(id).entry.job;
    assert_eq!(job.state, Interrupted, "{}", job.reason);
    assert_eq!((job.last_attempt, job.memory_stops), (1, 0));
}

/// Ending the scheduler properly is part of an update. That says nothing about
/// what happens to the machine later.
#[test]
fn a_proper_end_excuses_no_later_crash() {
    for of_the_machine in [false, true] {
        let mut life = with_settings(AUTOMATIC);
        let id = life.submit(gpu("a", "5 GB"));
        life.pass(MINUTE);
        if of_the_machine {
            life.restart();
        } else {
            life.ended_properly();
        }
        life.pass(MINUTE);
        assert_eq!(life.state(id), Running);
        life.crash();
        assert_eq!(life.state(id), Interrupted, "machine: {of_the_machine}");
        assert_eq!(life.work(MINUTE), 1, "machine: {of_the_machine}");
    }
}

// ---------------------------------------------------------------- how much together

#[test]
fn together_gpu_jobs_get_as_much_as_the_limit_says_and_no_more() {
    for (settings, fits, too_big) in [
        (FIXED, "12.4 GB", "12.5 GB"),
        (AUTOMATIC, "15.6 GB", "15.7 GB"),
    ] {
        let next_to_26 = |size: &str| {
            let mut life = with_settings(settings);
            life.submit(gpu("a", "26 GB"));
            life.pass(MOMENT);
            life.submit(gpu("b", size));
            life.pass(2);
            assert_eq!(life.state(1), Running);
            life
        };
        let mut life = next_to_26(fits);
        let note = life.view(2).note;
        assert_eq!(life.state(2), Running, "26 and {fits}: {note}");

        let mut life = next_to_26(too_big);
        life.pass(HOUR);
        let view = life.view(2);
        assert_eq!(life.state(2), Queued, "26 and {too_big}");
        assert!(
            view.note.contains("GPU jobs together would use"),
            "{}",
            view.note
        );
        assert!(view.short_mb.is_some_and(|mb| mb < 110), "{view:?}");
        life.finish(&[1]);
        assert_eq!(life.state(2), Running);
    }
}

#[test]
fn a_gpu_job_that_is_alone_may_be_bigger_than_the_limit() {
    for settings in [FIXED, AUTOMATIC] {
        let mut life = with_settings(settings);
        life.submit(gpu("big", "45 GB"));
        life.pass(MOMENT);
        assert_eq!(life.state(1), Running);
        // But then it stays alone, and only on the GPU.
        life.submit(gpu("small", "1 GB"));
        life.submit(job("other", 1_000));
        life.pass(MINUTE);
        assert_eq!(life.states(), [Running, Queued, Running]);
    }
}

#[test]
fn if_macos_does_not_say_how_much_there_is_gpu_jobs_run_one_at_a_time() {
    for settings in [FIXED, AUTOMATIC] {
        let mut life = with_settings(settings);
        // Nobody has asked it yet.
        life.world(|w| w.gpu_system_mb = None);
        life.submit(gpu("a", "5 GB"));
        life.submit(gpu("b", "5 GB"));
        life.submit(job("other", 1_000));
        life.pass(MINUTE);
        assert_eq!(life.states(), [Queued, Queued, Running]);
        assert!(life.alarms().is_empty(), "{:?}", life.alarms());

        life.world(|w| w.gpu_system_mb = Some(None));
        life.ask(|s| s.set_gpu_limit(None));
        life.pass(HOUR);
        assert_eq!(life.states(), [Running, Queued, Running]);
        assert_eq!(life.alarms(), ["gpu_limit_unknown"]);
        life.killed_at_once();
        life.pass(MINUTE);
        assert_eq!(life.states(), [Running, Queued, Running]);

        let limit_mb = Some(mb("52 GB"));
        life.world(|w| w.gpu_system_mb = Some(limit_mb));
        life.ask(|s| s.set_gpu_limit(limit_mb));
        life.pass(MOMENT);
        assert_eq!(life.states(), [Running; 3]);
        assert!(life.alarms().is_empty(), "{:?}", life.alarms());
    }
}

/// Nobody is stopped for it: it may be hours of work. But nobody is let in as
/// long as it is so.
#[test]
fn a_gpu_job_that_grows_keeps_the_next_one_out() {
    let mut life = with_settings(FIXED);
    life.submit(gpu("grows", "20 GB"));
    life.submit(gpu("other", "10 GB"));
    let uses = |life: &Life, id, size| {
        life.world(|w| w.uses.insert(id, mb(size)));
    };
    uses(&life, 1, "20 GB");
    uses(&life, 2, "10 GB");
    life.pass(MINUTE);
    assert!(life.alarms().is_empty(), "{:?}", life.alarms());

    uses(&life, 1, "32 GB");
    life.pass(3);
    assert_eq!(life.alarms(), ["gpu_over_limit"]);
    life.pass(HOUR);
    assert_eq!(life.states(), [Running, Running]);
    assert_eq!(life.alarms(), ["gpu_over_limit"]);
    assert!(
        life.world(|w| w.first_told_at.is_none()),
        "nobody was asked to end"
    );

    life.finish(&[2]);
    life.submit(gpu("next", "5 GB"));
    life.submit(job("without", 5_000));
    life.pass(HOUR);
    assert_eq!(life.states(), [Running, Succeeded, Queued, Running]);
    let note = life.view(3).note;
    assert!(note.contains("GPU jobs together would use"), "{note}");
    life.finish(&[1]);
    assert_eq!(life.state(3), Running);
}

#[test]
fn memory_that_a_gpu_job_does_not_give_back_is_mentioned_until_it_is_back() {
    for another_one_runs in [false, true] {
        let mut life = with_settings(AUTOMATIC);
        life.submit(gpu("a", "10 GB"));
        life.pass(MINUTE);
        life.world(|w| w.wired_mb = mb("15 GB"));
        life.pass(HOUR);
        life.world(|w| w.wired_mb = mb("12 GB"));
        life.finish(&[1]);
        life.pass(9 * MINUTE);
        assert!(life.alarms().is_empty(), "that may take a moment");
        life.pass(2 * MINUTE);
        assert_eq!(life.alarms(), ["gpu_leak"]);

        if another_one_runs {
            let next = life.submit(gpu("b", "26 GB"));
            life.pass(MOMENT);
            assert_eq!(life.state(next), Running);
            assert_eq!(life.alarms(), ["gpu_leak"]);
            life.finish(&[next]);
            life.pass(11 * MINUTE);
            assert_eq!(life.alarms(), ["gpu_leak"], "it is not normal by now");
        }
        life.world(|w| w.wired_mb = mb("6 GB"));
        life.pass(MINUTE + MOMENT);
        assert!(life.alarms().is_empty(), "{:?}", life.alarms());
    }
}

// ---------------------------------------------------------------- who is next

#[test]
fn an_urgent_gpu_job_is_next_however_many_have_waited_for_long() {
    for (settings, at_once) in [(AUTOMATIC, true), ("gpu_slots = 1", false)] {
        let mut life = with_settings(settings);
        for n in 0..20 {
            life.submit(gpu(&format!("normal {n}"), "26 GB"));
        }
        // By now the GPU is kept free for the second one.
        life.pass(HOUR);
        assert_eq!(life.on_gpu(), 1);
        assert!(life.view(2).entry.job.line.shares_kept_ms.is_some());
        let urgent = life.submit(NewJob {
            level: Level::Urgent,
            ..gpu("urgent", "6 GB")
        });
        life.pass(MOMENT);
        if !at_once {
            assert_eq!(life.view(urgent).ahead, Some(0));
            assert_eq!(life.state(urgent), Queued);
            life.finish(&[1]);
        }
        assert_eq!(life.state(urgent), Running, "{settings:?}");
        assert_eq!(life.state(2), Queued);
        life.finish(&[1, urgent]);
        assert_eq!(life.state(2), Running, "and then the others go on");
    }
}
