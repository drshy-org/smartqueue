//! Shares, from the request to the end of the job.

use super::*;
use crate::proto::JobReply;
use crate::sched::ConfigFault;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

fn shares(of: &[(&str, u32)]) -> Shares {
    of.iter().map(|&(name, n)| (name.to_owned(), n)).collect()
}

fn with(name: &str, of: &[(&str, u32)]) -> NewJob {
    NewJob {
        sent_shares: shares(of),
        ..job(name, 1_000)
    }
}

fn on_gpu(name: &str, of: &[(&str, u32)]) -> NewJob {
    NewJob {
        uses_gpu: true,
        ..with(name, of)
    }
}

/// There are also two licenses.
fn licensed() -> Life {
    let mut life = quiet();
    life.rules.shares.insert("license".into(), 2);
    life
}

fn change_totals(life: &mut Life, of: &[(&str, u32)]) {
    life.rules.shares = shares(of);
    let rules = life.rules.clone();
    life.ask(|s| s.set_rules(rules, None));
}

/// Something that nobody may end.
fn stays(w: &mut World) -> Member {
    Member {
        ident: w.new_ident(),
        main: false,
        holds_lock: false,
        stubborn: true,
        noticed: true,
        spared: true,
        stray: false,
        mb: 10,
        grows_to_mb: 10,
    }
}

/// Something that may have come out of any of the jobs that run.
fn appears_somewhere(w: &mut World) {
    let ident = w.new_ident();
    for i in 0..w.runs.len() {
        let stray = Member {
            ident: ident.clone(),
            spared: false,
            stray: true,
            ..stays(w)
        };
        w.runs[i].members.push(stray);
    }
}

/// Something of this job stays when its command ends, and nobody may end it.
fn ends_and_leaves_something(life: &mut Life, id: JobId) {
    life.world(|w| {
        let member = stays(w);
        let run = w.runs.iter_mut().find(|r| r.job == id).unwrap();
        run.members.push(member);
        w.done.insert(id);
    });
}

fn leaves_something(life: &mut Life, id: JobId) {
    ends_and_leaves_something(life, id);
    life.pass(10);
    assert_eq!(life.view(id).entry.job.state, Succeeded);
}

fn its_shares(life: &mut Life, id: JobId) -> Shares {
    life.view(id).entry.job.shares
}

#[test]
fn whoever_uses_the_gpu_has_a_share_of_it_and_nobody_has_any_other_unasked() {
    let mut life = licensed();
    life.rules.gpu_share_default = 40;
    let ids = [
        with("a", &[]),
        on_gpu("b", &[]),
        on_gpu("c", &[("gpu", 30), ("license", 1)]),
        with("d", &[("gpu", 5)]),
    ]
    .map(|new| life.submit(new));
    let found = ids.map(|id| its_shares(&mut life, id));
    let wanted = [
        shares(&[]),
        shares(&[("gpu", 40)]),
        shares(&[("gpu", 30), ("license", 1)]),
        shares(&[("gpu", 5)]),
    ];
    assert_eq!(found, wanted);
    life.pass(3);
    assert_eq!(life.states(), [Running; 4]);
    let machine = life.ask(Scheduler::machine);
    let all: Vec<_> = machine
        .shares
        .into_iter()
        .map(|s| (s.name, s.taken, s.total, s.by))
        .collect();
    assert_eq!(
        all,
        [
            ("gpu".into(), 75, 100, vec![2, 3, 4]),
            ("license".into(), 1, 2, vec![3])
        ]
    );
    assert_eq!(machine.gpu.running, 3);
}

#[test]
fn what_can_never_be_had_is_refused_at_once() {
    let mut life = licensed();
    for (of, why) in [
        (&[("gpu", 0)][..], "must be at least 1"),
        (&[("gpu", 101)], "takes 101 of `gpu`"),
        (&[("license", 3)], "takes 3 of `license`"),
        (
            &[("site", 1)],
            "no share `site` in the settings, only gpu, license",
        ),
    ] {
        for uses_gpu in [false, true] {
            let new = NewJob {
                uses_gpu,
                ..with("a", of)
            };
            let Err(Refusal::BadValue(said)) = life.try_submit(new) else {
                panic!("{of:?} was accepted")
            };
            assert!(said.contains(why), "{said}");
        }
    }
    assert!(life.states().is_empty());
}

#[test]
fn a_repeated_request_means_the_same_job_only_with_the_same_shares() {
    let mut life = licensed();
    let id = life.submit(on_gpu("a", &[]));
    // Nothing said, or the same said, is the same.
    assert_eq!(life.submit(on_gpu("a", &[])), id);
    assert_eq!(life.submit(on_gpu("a", &[("gpu", 50)])), id);
    for other in [&[("gpu", 49)][..], &[("license", 1)]] {
        let refused = life.try_submit(on_gpu("a", other)).unwrap_err();
        assert!(
            matches!(refused, Refusal::RequestIdConflict(_)),
            "{refused:?}"
        );
    }
    let id = life.submit(with("b", &[("license", 1)]));
    assert!(life.try_submit(with("b", &[])).is_err());
    // Another share for the next run does not change what was submitted.
    life.pass(3);
    life.ask(|s| s.cancel(id, "tests", false)).unwrap();
    life.pass(3);
    let wish = Retry {
        shares: shares(&[("license", 2)]),
        ..Retry::default()
    };
    life.ask(|s| s.retry(id, wish)).unwrap();
    assert_eq!(its_shares(&mut life, id), shares(&[("license", 2)]));
    assert_eq!(life.submit(with("b", &[("license", 1)])), id);
    assert!(life.try_submit(with("b", &[("license", 2)])).is_err());
}

#[test]
fn a_retry_may_change_some_of_the_shares() {
    let mut life = licensed();
    let id = life.submit(on_gpu("a", &[("license", 1)]));
    life.pass(3);
    life.ask(|s| s.cancel(id, "tests", false)).unwrap();
    life.pass(3);
    let wish = |of| Retry {
        shares: shares(of),
        ..Retry::default()
    };
    for bad in [&[("gpu", 0)][..], &[("license", 3)], &[("site", 1)]] {
        let refused = life.ask(|s| s.retry(id, wish(bad))).unwrap_err();
        assert!(matches!(refused, Refusal::BadValue(_)), "{refused:?}");
    }
    assert_eq!(life.states(), [Cancelled]);
    life.ask(|s| s.retry(id, wish(&[("gpu", 100)]))).unwrap();
    let now = shares(&[("gpu", 100), ("license", 1)]);
    assert_eq!(its_shares(&mut life, id), now);
    // And without a word they stay.
    life.pass(3);
    life.ask(|s| s.cancel(id, "tests", false)).unwrap();
    life.pass(3);
    life.ask(|s| s.retry(id, Retry::default())).unwrap();
    assert_eq!(its_shares(&mut life, id), now);
}

#[test]
fn a_smaller_total_stops_nobody_and_sends_away_only_who_can_never_start() {
    let mut life = licensed();
    let runs = life.submit(with("runs", &[("license", 2)]));
    life.pass(3);
    let big = life.submit(with("big", &[("license", 2)]));
    let small = life.submit(with("small", &[("license", 1)]));
    life.pass(3);
    assert_eq!(life.states(), [Running, Queued, Queued]);
    change_totals(&mut life, &[("gpu", 100), ("license", 1)]);
    life.pass(HOUR);
    assert_eq!(life.states(), [Running, GaveUp, Queued]);
    let reason = life.view(big).entry.job.reason;
    assert!(reason.contains("takes 2 of `license`"), "{reason}");
    let note = life.view(small).note;
    assert_eq!(
        note,
        "the share of `license` is not enough: it takes 1, and 2 of 1 are taken (job 1)"
    );
    life.world(|w| w.done.insert(runs));
    life.pass(3);
    assert_eq!(life.states(), [Succeeded, GaveUp, Running]);
    // The whole kind is gone.
    let last = life.submit(with("last", &[("license", 1)]));
    life.pass(3);
    change_totals(&mut life, &[("gpu", 100)]);
    life.pass(3);
    assert_eq!(life.states(), [Succeeded, GaveUp, Running, GaveUp]);
    let reason = life.view(last).entry.job.reason;
    assert!(reason.contains("no share `license`"), "{reason}");
    assert!(life.alarms().is_empty(), "{:?}", life.alarms());
}

#[test]
fn shares_are_held_until_all_of_the_job_is_gone() {
    let mut life = licensed();
    // While it stops.
    let first = life.submit(with("a", &[("license", 2)]));
    life.world(|w| w.deaf.insert(first));
    let next = life.submit(with("b", &[("license", 1)]));
    life.pass(3);
    life.ask(|s| s.cancel(first, "tests", false)).unwrap();
    life.pass(5);
    assert_eq!(life.states(), [Stopping, Queued]);
    life.until(MINUTE, is(first, Cancelled));
    life.pass(3);
    assert_eq!(life.view(next).entry.job.state, Running);
}

#[test]
fn what_is_left_of_a_finished_job_keeps_the_gpu_and_nothing_else() {
    let mut life = licensed();
    let first = life.submit(on_gpu("a", &[("gpu", 60), ("license", 2)]));
    life.pass(3);
    leaves_something(&mut life, first);
    let license = life.submit(with("b", &[("license", 2)]));
    let half = life.submit(on_gpu("c", &[]));
    let rest = life.submit(on_gpu("d", &[("gpu", 40)]));
    life.pass(HOUR);
    assert_eq!(life.states(), [Succeeded, Running, Queued, Running]);
    let note = life.view(half).note;
    let who = "job 1, which is over, but something of it is still there, 4";
    assert!(note.contains("100 of 100 are taken"), "{note}");
    assert!(note.contains(&who.replace("job", "jobs")), "{note}");
    let machine = life.ask(Scheduler::machine);
    assert_eq!(machine.shares[0].by, [first, rest]);
    assert_eq!(machine.shares[1].by, [license]);
    // The scheduler starts again, and has not forgotten it.
    life.sched = None;
    life.pass(HOUR);
    assert_eq!(life.view(half).entry.job.state, Queued);
    life.world(|w| w.runs.retain(|r| r.job != first));
    life.pass(MINUTE);
    assert_eq!(life.view(half).entry.job.state, Running);
}

/// A share of the GPU is no reason to treat it with more care when memory runs
/// out, and the limit for GPU memory does not count it.
#[test]
fn whoever_only_has_a_share_is_stopped_like_any_other_job() {
    let mut life = quiet();
    life.ask(|s| s.set_gpu_limit(Some(20_000)));
    let new = NewJob {
        need_mb: 30_000,
        ..with("shares", &[("gpu", 50)])
    };
    let shares = life.submit(new);
    let computes = life.submit(NewJob {
        need_mb: 10_000,
        ..on_gpu("computes", &[])
    });
    life.pass(5);
    assert_eq!(life.states(), [Running, Running]);
    life.squeeze(1_000);
    life.until(MINUTE, |w| w.ledger[&shares].job.memory_stops == 1);
    assert_eq!(life.view(computes).entry.job.memory_stops, 0);
}

/// The same machine again and again: a big one that needs two kinds, and small
/// ones that always want one of the two.
#[test]
fn whoever_needs_two_kinds_gets_its_turn_in_the_real_scheduler() {
    let mut life = licensed();
    let small = |life: &mut Life, n: u64| {
        let kind = [("gpu", 50), ("license", 1)][(n % 2) as usize];
        life.submit(with(&format!("s{n}"), &[kind]))
    };
    let mut count = 0;
    for _ in 0..6 {
        small(&mut life, count);
        count += 1;
    }
    life.pass(10);
    let big = life.submit(with("big", &[("gpu", 100), ("license", 2)]));
    for minute in 1..=60 {
        // One of the running ones ends every minute, never two at once, and
        // for each that has gone another one comes.
        let running = life.world(|w| {
            let mut jobs = w.ledger.values().filter(|e| e.job.state == Running);
            jobs.next().map(|e| e.job.id)
        });
        life.world(|w| w.done.extend(running));
        small(&mut life, count);
        count += 1;
        life.pass(MINUTE);
        if life.view(big).entry.job.state == Running {
            println!("after {minute} minutes");
            assert!(minute <= 20, "{minute}");
            return;
        }
    }
    panic!("{}", life.view(big).note);
}

#[test]
fn whatever_nobody_stops_keeps_all_shares_until_the_job_is_over() {
    let mut life = licensed();
    life.rules.leftover_wait_ms = 60_000;
    let first = life.submit(on_gpu("a", &[("gpu", 60), ("license", 2)]));
    life.pass(3);
    ends_and_leaves_something(&mut life, first);
    let license = life.submit(with("b", &[("license", 1)]));
    let half = life.submit(on_gpu("c", &[]));
    let small = life.submit(on_gpu("d", &[("gpu", 40)]));
    // Its result is not there yet, and it still counts as running.
    life.pass(50);
    assert_eq!(life.states(), [Running, Queued, Queued, Running]);
    let machine = life.ask(Scheduler::machine);
    assert_eq!(machine.shares[0].by, [first, small]);
    assert_eq!(machine.shares[1].by, [first]);
    life.pass(20);
    assert_eq!(life.states(), [Succeeded, Running, Queued, Running]);
    assert_eq!(life.view(license).entry.job.state, Running);
    assert_eq!(life.view(half).entry.job.state, Queued);
}

#[test]
fn one_process_that_two_jobs_may_have_started_counts_once() {
    let mut life = licensed();
    let small = life.submit(on_gpu("a", &[("gpu", 30)]));
    let big = life.submit(on_gpu("b", &[("gpu", 60)]));
    life.pass(3);
    life.world(|w| {
        appears_somewhere(w);
        w.done.extend([small, big]);
    });
    life.pass(20);
    assert_eq!(life.states(), [Succeeded, Succeeded]);
    let machine = life.ask(Scheduler::machine);
    assert_eq!(machine.shares[0].by, [big]);
    let next = life.submit(on_gpu("c", &[("gpu", 40)]));
    life.pass(3);
    assert_eq!(life.view(next).entry.job.state, Running);
}

#[test]
fn settings_that_cannot_be_read_send_nobody_away() {
    let mut life = licensed();
    let first = life.submit(with("a", &[("license", 2)]));
    let next = life.submit(with("b", &[("license", 1)]));
    life.pass(3);
    // The scheduler starts again, and has to do with the usual settings.
    life.sched = None;
    let rules = life.rules.clone();
    life.rules.shares = shares(&[("gpu", 100)]);
    let fault = ConfigFault {
        text: "x".into(),
        closed: true,
    };
    life.ask(|s| s.set_config_fault(Some(fault)));
    life.pass(HOUR);
    assert_eq!(life.states(), [Running, Queued]);
    // Now somebody has mended them.
    life.rules = rules.clone();
    life.ask(|s| s.set_rules(rules, None));
    life.world(|w| w.done.insert(first));
    life.pass(5);
    assert_eq!(life.view(next).entry.job.state, Running);
}

#[test]
fn a_moment_without_an_answer_from_macos_takes_nothing_from_who_waits() {
    let mut life = quiet();
    life.submit(on_gpu("a", &[]));
    life.pass(3);
    let big = life.submit(on_gpu("b", &[("gpu", 100)]));
    life.pass(HOUR);
    let since = |life: &mut Life| life.view(big).entry.job.line.shares_kept_ms;
    let kept = since(&mut life);
    assert!(kept.is_some());
    life.sched = None;
    let limit_mb = life.world(|w| w.gpu_system_mb.take());
    let small = life.submit(on_gpu("c", &[("gpu", 10)]));
    life.pass(3);
    let note = life.view(big).note;
    assert!(note.contains("macOS has not said yet"), "{note}");
    assert_eq!(since(&mut life), kept);
    life.world(|w| w.gpu_system_mb = limit_mb);
    life.ask(|s| s.set_gpu_limit(limit_mb.flatten()));
    life.pass(HOUR);
    assert_eq!(life.view(small).entry.job.state, Queued);
    assert!(
        life.view(small).note.contains("kept free for job 2"),
        "{}",
        life.view(small).note
    );
}

#[test]
fn a_retry_can_drop_a_share_that_does_not_exist_any_more() {
    let mut life = licensed();
    life.submit(with("a", &[("license", 2)]));
    let id = life.submit(with("b", &[("license", 1), ("gpu", 5)]));
    life.pass(3);
    change_totals(&mut life, &[("gpu", 100)]);
    life.pass(3);
    assert_eq!(life.states(), [Running, GaveUp]);
    let wish = |of| Retry {
        shares: shares(of),
        ..Retry::default()
    };
    for (of, why) in [
        (&[][..], "say license=0"),
        (&[("site", 0)], "takes no share of `site`"),
    ] {
        let Err(Refusal::BadValue(said)) = life.ask(|s| s.retry(id, wish(of))) else {
            panic!("{of:?} was accepted")
        };
        assert!(said.contains(why), "{said}");
    }
    life.ask(|s| s.retry(id, wish(&[("license", 0)]))).unwrap();
    assert_eq!(its_shares(&mut life, id), shares(&[("gpu", 5)]));
    life.pass(3);
    assert_eq!(life.view(id).entry.job.state, Running);
}

#[test]
fn what_is_left_of_a_job_keeps_the_share_that_it_had() {
    let mut life = licensed();
    let id = life.submit(on_gpu("a", &[("gpu", 80), ("license", 1)]));
    life.pass(3);
    ends_and_leaves_something(&mut life, id);
    life.world(|w| {
        // It is not certain that this belongs to the job.
        let rest = w.runs[0].members.last_mut().unwrap();
        (rest.spared, rest.stray) = (false, true);
        w.done.remove(&id);
    });
    life.ask(|s| s.cancel(id, "tests", false)).unwrap();
    life.pass(20);
    assert_eq!(life.states(), [Cancelled]);
    let wish = |of| Retry {
        shares: shares(of),
        ..Retry::default()
    };
    let refused = life.ask(|s| s.retry(id, wish(&[("gpu", 10)]))).unwrap_err();
    assert!(matches!(refused, Refusal::BadValue(_)), "{refused:?}");
    life.ask(|s| s.retry(id, wish(&[("license", 2)]))).unwrap();
    let now = shares(&[("gpu", 80), ("license", 2)]);
    assert_eq!(its_shares(&mut life, id), now);
}

#[test]
fn a_running_job_does_not_hide_what_a_finished_one_has_left() {
    let mut life = licensed();
    let other = life.submit(with("a", &[("license", 1)]));
    let on_it = life.submit(on_gpu("b", &[("gpu", 60)]));
    life.pass(3);
    // Nobody knows which of the two has started this one.
    life.world(|w| {
        appears_somewhere(w);
        w.done.insert(on_it);
    });
    life.pass(20);
    assert_eq!(life.states(), [Running, Succeeded]);
    let machine = life.ask(Scheduler::machine);
    assert_eq!(machine.shares[0].by, [on_it]);
    assert_eq!(machine.shares[1].by, [other]);
    let next = life.submit(on_gpu("c", &[("gpu", 41)]));
    life.pass(5);
    assert_eq!(life.view(next).entry.job.state, Queued);
}

/// Two jobs that overlap, and the first one has ended. The second one goes on,
/// as does a process that may have come out of either of them.
fn overlapping() -> (Life, [JobId; 2]) {
    let mut life = licensed();
    let ids = [("a", 60), ("b", 30)].map(|(name, gpu)| life.submit(on_gpu(name, &[("gpu", gpu)])));
    life.pass(3);
    life.world(|w| {
        appears_somewhere(w);
        w.done.insert(ids[0]);
    });
    life.pass(5);
    assert_eq!(life.states(), [Succeeded, Running]);
    (life, ids)
}

fn on_the_gpu(life: &mut Life) -> Vec<JobId> {
    life.ask(Scheduler::machine).shares[0].by.clone()
}

#[test]
fn what_may_be_anybodys_keeps_a_share_for_a_minute_and_no_longer() {
    let (mut life, [first, second]) = overlapping();
    let next = life.submit(on_gpu("c", &[("gpu", 70)]));
    // Others of that kind that come later do not make it last longer.
    for _ in 0..5 {
        life.pass(10);
        life.world(appears_somewhere);
        assert_eq!(life.view(next).entry.job.state, Queued);
        assert_eq!(on_the_gpu(&mut life), [first, second]);
    }
    life.pass(20);
    assert_eq!(life.view(next).entry.job.state, Running);
    assert_eq!(on_the_gpu(&mut life), [second, next]);
    // It is still named, and as long as it is there, the job does not run again.
    let view = life.view(first);
    assert_eq!(view.left_alone.len(), 6);
    assert!(view.entry.job.let_go);
    // Whoever reads this finds what has always been there, and one line more.
    assert!(
        view.note
            .starts_with("something that it has started is still running")
    );
    let home = crate::paths::Home::new("/x".into());
    let notes = JobReply::new(&view, &home).notes;
    assert!(
        notes.len() == 1 && notes[0].contains("is free again"),
        "{notes:?}"
    );
    life.ask(|s| s.cancel(second, "x", true)).unwrap();
    assert!(life.view(first).entry.job.left_behind);
}

#[test]
fn a_new_scheduler_does_not_know_how_long_that_was() {
    let (mut life, [first, second]) = overlapping();
    life.pass(50);
    life.sched = None;
    life.pass(50);
    assert_eq!(on_the_gpu(&mut life), [first, second]);
    life.pass(20);
    assert_eq!(on_the_gpu(&mut life), [second]);
    // But what it has given back stays free.
    life.sched = None;
    life.pass(1);
    assert_eq!(on_the_gpu(&mut life), [second]);
}

#[test]
fn a_share_is_kept_after_all_once_it_shows_that_something_is_its_own() {
    let (mut life, [first, second]) = overlapping();
    life.pass(70);
    assert_eq!(on_the_gpu(&mut life), [second]);
    let known = |w: &mut World, is_known| {
        let run = w.runs.iter_mut().find(|r| r.job == first).unwrap();
        run.members.iter_mut().for_each(|m| m.spared = is_known);
    };
    life.world(|w| known(w, true));
    life.pass(20);
    assert_eq!(on_the_gpu(&mut life), [first, second]);
    assert!(!life.view(first).entry.job.let_go);
    // From here on, it is a minute again.
    life.world(|w| known(w, false));
    life.pass(50);
    assert_eq!(on_the_gpu(&mut life), [first, second]);
    life.pass(30);
    assert_eq!(on_the_gpu(&mut life), [second]);
}

#[test]
fn whoever_is_to_run_again_does_not_take_back_what_is_free() {
    let mut life = licensed();
    let first = life.submit(on_gpu("a", &[("gpu", 60)]));
    let second = life.submit(on_gpu("b", &[("gpu", 30)]));
    life.pass(3);
    life.world(appears_somewhere);
    life.ask(|s| s.cancel(first, "x", true)).unwrap();
    life.pass(70);
    assert_eq!(life.states(), [Cancelled, Running]);
    let next = life.submit(on_gpu("c", &[("gpu", 70)]));
    life.pass(5);
    life.ask(|s| s.retry(first, Retry::default())).unwrap();
    for _ in 0..10 {
        assert_eq!(on_the_gpu(&mut life), [second, next]);
        assert_eq!(life.states(), [Queued, Running, Running]);
        life.pass(10);
    }
    // Then it starts like any other.
    life.world(|w| w.done.insert(next));
    life.world(|w| {
        for run in &mut w.runs {
            run.members.retain(|m| !m.stray);
        }
    });
    life.pass(20);
    assert_eq!(on_the_gpu(&mut life), [first, second]);
    assert!(!life.view(first).entry.job.let_go);
}

#[test]
fn to_run_again_does_not_make_the_minute_longer() {
    let mut life = licensed();
    let first = life.submit(on_gpu("a", &[("gpu", 60)]));
    let second = life.submit(on_gpu("b", &[("gpu", 30)]));
    life.pass(3);
    life.world(appears_somewhere);
    life.ask(|s| s.cancel(first, "x", true)).unwrap();
    life.pass(50);
    assert_eq!(on_the_gpu(&mut life), [first, second]);
    life.ask(|s| s.retry(first, Retry::default())).unwrap();
    life.pass(20);
    assert_eq!(on_the_gpu(&mut life), [second]);
}

#[test]
fn what_shows_that_it_belongs_to_the_job_keeps_its_share_for_as_long_as_it_stays() {
    type Change = fn(&mut Member);
    let kinds: [(&str, Change); 4] = [
        ("nobody may end it", |_| ()),
        ("proven, but it does not end", |m| m.spared = false),
        ("works for this job", |m| m.stray = true),
        ("holds the lock", |m| {
            (m.spared, m.stray, m.holds_lock) = (false, true, true);
        }),
    ];
    for (what, change) in kinds {
        let (mut life, [first, second]) = overlapping();
        life.world(|w| {
            let mut member = stays(w);
            change(&mut member);
            let run = w.runs.iter_mut().find(|r| r.job == first).unwrap();
            run.members.push(member);
        });
        life.pass(HOUR);
        assert_eq!(on_the_gpu(&mut life), [first, second], "{what}");
        // Once that is gone, what is left has its minute.
        life.world(|w| {
            let run = w.runs.iter_mut().find(|r| r.job == first).unwrap();
            run.members.pop();
        });
        life.pass(50);
        assert_eq!(on_the_gpu(&mut life), [first, second], "{what}");
        life.pass(30);
        assert_eq!(on_the_gpu(&mut life), [second], "{what}");
    }
}

#[test]
fn memory_that_is_in_use_still_counts_after_the_share_is_free() {
    let (mut life, [first, second]) = overlapping();
    life.world(|w| {
        for member in w.runs.iter_mut().flat_map(|r| &mut r.members) {
            if member.stray {
                (member.mb, member.grows_to_mb) = (14_000, 14_000);
            }
        }
        w.gpu_system_mb = Some(Some(30_000));
    });
    life.ask(|s| s.set_gpu_limit(Some(30_000)));
    life.pass(2 * MINUTE);
    assert_eq!(on_the_gpu(&mut life), [second]);
    let big = NewJob {
        need_mb: 12_000,
        ..on_gpu("c", &[("gpu", 10)])
    };
    let next = life.submit(big);
    life.pass(10);
    let view = life.view(next);
    assert_eq!(view.entry.job.state, Queued);
    assert!(view.note.contains("GPU"), "{}", view.note);
    life.world(|w| {
        for run in &mut w.runs {
            run.members.retain(|m| !m.stray);
        }
    });
    life.pass(20);
    assert_eq!(life.view(next).entry.job.state, Running);
    assert!(!life.view(first).entry.job.left_behind);
}

#[test]
fn what_is_kept_free_stays_so_while_the_job_before_ends() {
    let mut life = licensed();
    life.rules.leftover_wait_ms = 60_000;
    let first = life.submit(with("a", &[("license", 1)]));
    life.pass(3);
    let both = life.submit(with("b", &[("license", 2)]));
    life.pass(HOUR);
    ends_and_leaves_something(&mut life, first);
    let small = life.submit(with("c", &[("license", 1)]));
    // Its command has ended, but it does not have its result yet.
    life.pass(50);
    assert_eq!(life.states(), [Running, Queued, Queued]);
    let note = life.view(small).note;
    assert!(note.contains("kept free for job 2"), "{note}");
    life.pass(20);
    assert_eq!(life.states(), [Succeeded, Running, Queued]);
    assert_eq!(its_shares(&mut life, both), shares(&[("license", 2)]));
}

#[test]
fn settings_that_cannot_be_read_are_no_reason_to_drop_a_share() {
    let mut life = licensed();
    let id = life.submit(with("a", &[("license", 1)]));
    life.ask(|s| s.cancel(id, "x", false)).unwrap();
    life.sched = None;
    life.rules.shares = shares(&[("gpu", 100)]);
    let fault = ConfigFault {
        text: "x".into(),
        closed: true,
    };
    life.ask(|s| s.set_config_fault(Some(fault)));
    let refused = life.ask(|s| s.retry(id, Retry::default())).unwrap_err();
    let Refusal::BadValue(said) = refused else {
        panic!("{refused:?}");
    };
    assert!(
        said.contains("could not be read") && !said.contains("=0"),
        "{said}"
    );
}
