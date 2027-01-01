//! Who starts, and when: situations in which somebody waits for nothing.

use super::*;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;

/// It uses exactly what it asks for.
fn exact(life: &mut Life, new: NewJob) -> JobId {
    let need_mb = new.need_mb;
    let id = life.submit(new);
    life.world(|w| w.uses.insert(id, need_mb));
    id
}

fn from(who: &str, new: NewJob) -> NewJob {
    NewJob {
        submitted_by: who.into(),
        ..new
    }
}

fn running(life: &Life) -> Vec<JobId> {
    life.world(|w| {
        let running = w.ledger.values().filter(|e| e.job.state == Running);
        running.map(|e| e.job.id).collect()
    })
}

/// A job that has used a little more than it asked for asks for a margin the
/// next time, and other programs leave a little less than that.
fn wants_its_margin_back(life: &mut Life) -> (JobId, JobId) {
    life.world(|w| w.outside_mb = 8_000);
    let tiny = exact(life, from("a", job("tiny", 500)));
    let big = life.submit(from("b", job("big", 40_000)));
    life.world(|w| w.uses.insert(big, 44_000));
    life.pass(10);
    // Next to each other, and the reserve is not touched.
    assert_eq!(life.states(), [Running, Running]);
    assert!(life.world(|w| w.available_mb()) > RESERVE_MB);
    life.world(|w| {
        w.runs[1].told = true;
        w.runs[1].told_by_others = true;
    });
    life.pass(5);
    assert_eq!(life.view(big).entry.job.state, Requeued);
    (tiny, big)
}

#[test]
fn a_margin_does_not_keep_everybody_out_until_a_tiny_job_has_ended() {
    let mut life = quiet();
    let (tiny, big) = wants_its_margin_back(&mut life);
    life.pass(20 * MINUTE);
    let small: Vec<_> = (0..10)
        .map(|n| exact(&mut life, from("c", job(&format!("s{n}"), 1_000))))
        .collect();
    // The tiny one goes on all day.
    life.pass(12 * HOUR);
    let now_running = running(&life);
    let (first, note) = (life.view(big).note, life.view(small[0]).note);
    assert!(
        now_running.len() > 1,
        "for 12 hours only {now_running:?} runs (job {tiny}, 500 MB), {} MB are available; \
         the big one: {first}; the small ones: {note}",
        life.world(|w| w.available_mb())
    );
}

/// What the big one needs of the GPU is kept for it until it starts, or it might
/// lose that while it waits for memory. The others may use the rest.
#[test]
fn while_the_next_one_waits_for_memory_the_rest_of_the_gpu_is_used() {
    let mut life = quiet();
    life.ask(|s| s.set_gpu_limit(Some(52_000)));
    // Runs for hours and does not use the GPU.
    let night = exact(&mut life, from("a", job("night", 30_000)));
    let big = exact(&mut life, from("b", on_gpu("big", 38_000)));
    life.pass(16 * MINUTE);
    // Next to the big one there are 3.6 GB on the GPU.
    let too_big = exact(&mut life, from("c", on_gpu("too big", 5_000)));
    for n in 0..2 * 12 {
        // Each of the small ones takes five minutes.
        let small = exact(&mut life, from("d", on_gpu(&format!("s{n}"), 3_000)));
        life.pass(5 * MINUTE);
        assert_eq!(running(&life), [night, small], "{}", life.view(small).note);
        life.world(|w| w.done.insert(small));
        life.pass(10);
    }
    let note = life.view(too_big).note;
    assert!(note.contains(&format!("kept free for job {big}")), "{note}");
    assert_eq!(life.view(big).after, [night]);
    // And as soon as there is memory, nothing else is in its way.
    life.world(|w| w.done.insert(night));
    life.pass(10);
    assert!(running(&life).contains(&big), "{}", life.view(big).note);
}

#[test]
fn a_cancel_does_not_make_the_machine_less_calm() {
    let mut waited = Vec::new();
    for cancels in [false, true] {
        let mut life = quiet();
        life.submit(job("a", 10_000));
        for stops in 1..=2 {
            life.until(100, is(1, Running));
            life.squeeze(1_000);
            life.until(20, |w| w.ledger[&1].job.memory_stops == stops);
            life.relax();
        }
        life.pass(MINUTE);
        // From now on nothing is ever wrong with the memory. But every fourth
        // minute somebody cancels a small job that needs a moment to end.
        let mut started = None;
        for round in 0..45 {
            let id = exact(&mut life, job(&format!("s{round}"), 100));
            life.world(|w| w.deaf.insert(id));
            life.pass(3 * MINUTE);
            if cancels {
                life.ask(|s| s.cancel(id, "tests", false)).unwrap();
            }
            life.pass(MINUTE);
            if life.world(|w| w.ledger[&1].job.last_attempt == 3) {
                started = Some((round + 1) * 4);
                break;
            }
        }
        println!(
            "cancels: {cancels}: started again after {started:?} minutes: {}",
            life.view(1).note
        );
        waited.push(started);
    }
    assert!(waited.iter().all(Option::is_some), "{waited:?}");
}

#[test]
fn a_cancel_does_not_take_away_what_is_kept_free() {
    let mut life = quiet();
    life.submit(job("a", 40_000));
    for stops in 1..=2 {
        life.until(100, is(1, Running));
        life.squeeze(1_000);
        life.until(20, |w| w.ledger[&1].job.memory_stops == stops);
        life.relax();
    }
    // Others take its memory while it waits for calm.
    let old = exact(&mut life, job("old", 30_000));
    let small = exact(&mut life, job("small", 100));
    life.world(|w| w.deaf.insert(small));
    life.pass(25 * MINUTE);
    assert_eq!(life.states(), [Requeued, Running, Running]);
    assert!(life.view(1).entry.job.line.mem_kept_ms.is_some());
    life.ask(|s| s.cancel(small, "tests", false)).unwrap();
    life.pass(30);
    let next = exact(&mut life, job("next", 20_000));
    life.world(|w| w.done.insert(old));
    life.pass(2 * MINUTE);
    let view = life.view(1);
    assert_eq!(
        (view.entry.job.state, life.view(next).entry.job.state),
        (Running, Queued),
        "{}",
        view.note
    );
}

#[test]
fn the_alarm_about_too_many_processes_ends() {
    let mut life = quiet();
    exact(&mut life, job("long", 1_000));
    life.pass(3);
    life.world(|w| w.no_processes = true);
    let id = life.submit(job("b", 1_000));
    life.pass(10);
    assert_eq!(life.alarms(), ["no_processes"]);
    // Nobody wants to start anything any more, and there is room again.
    life.ask(|s| s.cancel(id, "tests", false)).unwrap();
    life.world(|w| w.no_processes = false);
    life.pass(10 * HOUR);
    let alarms = life.ask(|s| s.list(None, None)).unwrap().alarms;
    assert!(alarms.is_empty(), "ten hours later: {alarms:?}");
}

#[test]
fn a_job_that_other_programs_keep_out_does_not_cost_its_submitter_the_turn() {
    let mut turns = Vec::new();
    for kept_out in [false, true] {
        let mut life = quiet();
        // Other programs need 20 GB, all day long.
        life.world(|w| w.outside_mb = 20_000);
        if kept_out {
            let first = life.submit(from("a", job("a0", 45_000)));
            life.pass(3);
            let note = life.view(first).note;
            assert!(note.contains("would not even fit alone"), "{note}");
        }
        // Only one of these fits at a time.
        let mine = life.submit(from("a", job("a1", 30_000)));
        for n in 0..12 {
            life.submit(from("b", job(&format!("b{n}"), 30_000)));
        }
        let mut before = 0;
        for _ in 0..13 {
            life.pass(3);
            let now_running = running(&life);
            assert_eq!(now_running.len(), 1);
            if now_running == [mine] {
                break;
            }
            before += 1;
            life.pass(20 * MINUTE);
            life.world(|w| w.done.extend(&now_running));
        }
        println!("kept out: {kept_out}: {before} of `b` ran first");
        turns.push(before);
    }
    assert!(turns.iter().all(|&n| n <= 1), "{turns:?}");
}

/// How many jobs of 3 GB that do not use the GPU run next to each other, while
/// `first` has the GPU, or has left 20 GB on it, and with a big GPU job in line
/// that cannot start before that is over.
fn small_ones_at_a_time(left_behind: bool, with_big: bool) -> usize {
    let mut life = quiet();
    life.ask(|s| s.set_gpu_limit(Some(52_000)));
    exact(&mut life, from("a", on_gpu("first", 20_000)));
    life.pass(3);
    if left_behind {
        life.world(|w| {
            let ident = w.new_ident();
            w.runs[0].members.push(Member {
                ident,
                main: false,
                holds_lock: false,
                stubborn: true,
                noticed: true,
                spared: true,
                stray: false,
                mb: 20_000,
                grows_to_mb: 20_000,
            });
            w.uses.remove(&1);
            w.done.insert(1);
        });
        life.pass(10);
    }
    if with_big {
        // The GPU may use 41 GB, so these two never fit together.
        let big = life.submit(from("b", on_gpu("big", 28_000)));
        life.pass(16 * MINUTE);
        assert_eq!(life.view(big).entry.job.state, Queued);
        println!("the big one: {}", life.view(big).note);
    }
    for n in 0..20 {
        exact(&mut life, from("c", job(&format!("s{n}"), 3_000)));
    }
    life.pass(20 * MINUTE);
    let count = running(&life).iter().filter(|&&id| id > 1).count();
    println!(
        "left behind: {left_behind}, with the big one: {with_big}: {count} small ones run, {} MB are available, the last one: {}",
        life.world(|w| w.available_mb()),
        life.view(20).note
    );
    count
}

#[test]
fn no_memory_is_kept_free_for_whom_the_gpu_keeps_out() {
    let without = small_ones_at_a_time(false, false);
    let with = small_ones_at_a_time(false, true);
    assert!(with + 1 >= without, "{with} instead of {without}");
}

#[test]
fn no_memory_is_kept_free_for_whom_the_rest_of_a_gpu_job_keeps_out() {
    let without = small_ones_at_a_time(true, false);
    let with = small_ones_at_a_time(true, true);
    assert!(with + 1 >= without, "{with} instead of {without}");
}

#[test]
fn who_could_not_be_started_has_not_passed_anybody() {
    let mut life = quiet();
    exact(&mut life, job("first", 30_000));
    life.pass(3);
    let big = life.submit(job("big", 40_000));
    life.world(|w| w.no_processes = true);
    life.submit(job("small", 1_000));
    life.pass(40);
    assert_eq!(running(&life), [1]);
    let line = life.view(big).entry.job.line;
    assert_eq!(
        (line.passed_over, line.mem_kept_ms),
        (0, None),
        "nothing has started since it came"
    );
}

#[test]
fn a_start_that_comes_to_nothing_does_not_give_away_what_was_kept_free() {
    let mut waited = Vec::new();
    for trouble in [false, true] {
        let mut life = quiet();
        let old = exact(&mut life, job("old", 30_000));
        life.pass(3);
        let big = exact(&mut life, job("big", 45_000));
        life.pass(16 * MINUTE);
        let small: Vec<_> = (0..20)
            .map(|n| exact(&mut life, job(&format!("s{n}"), 8_000)))
            .collect();
        life.pass(10);
        // One of them fits next to the big one.
        assert_eq!(running(&life), [old, small[0]]);
        if trouble {
            // Its supervisor is killed at once. The next one is fine.
            life.world(|w| w.stillborn.insert(big));
        }
        life.world(|w| w.done.insert(old));
        life.pass(20);
        println!("trouble: {trouble}: {:?}", running(&life));
        // Each of the small ones takes two hours.
        let mut minutes = None;
        for minute in 0..3 * 60 {
            if running(&life).contains(&big) {
                minutes = Some(minute);
                break;
            }
            if minute == 120 {
                let now_running = running(&life);
                life.world(|w| w.done.extend(now_running));
            }
            life.pass(MINUTE);
        }
        waited.push(minutes);
    }
    assert!(
        waited.iter().all(|m| m.is_some_and(|m| m <= 1)),
        "minutes until the big one runs: {waited:?}"
    );
}

/// Memory goes to whoever is first, and the GPU to the first that needs that.
/// The one does not wait for the other.
#[test]
fn the_first_gets_the_next_memory_and_the_second_the_gpu() {
    let mut life = quiet();
    life.ask(|s| s.set_gpu_limit(Some(52_000)));
    // These two run for hours.
    let night = exact(&mut life, from("a", job("night", 10_000)));
    let on_the_gpu = exact(&mut life, from("a", on_gpu("night on the GPU", 8_000)));
    let first = exact(&mut life, from("b", job("first", 45_000)));
    let second = exact(&mut life, from("c", on_gpu("second", 38_000)));
    life.pass(16 * MINUTE);
    let small = exact(&mut life, from("d", on_gpu("small", 5_000)));
    life.pass(HOUR);
    assert_eq!(running(&life), [night, on_the_gpu]);
    let kept = |life: &mut Life, id| {
        let line = life.view(id).entry.job.line;
        (line.shares_kept_ms.is_some(), line.mem_kept_ms.is_some())
    };
    assert_eq!(kept(&mut life, first), (false, true));
    assert_eq!(kept(&mut life, second), (true, false));
    for (ends, then) in [
        (night, vec![on_the_gpu, first]),
        (on_the_gpu, vec![first]),
        (first, vec![second]),
        (second, vec![small]),
    ] {
        life.world(|w| w.done.insert(ends));
        life.pass(10);
        assert_eq!(running(&life), then, "after {ends}");
    }
}

/// How many jobs of 3 GB that do not use the GPU run next to each other, for
/// hours, while `first` has the GPU or has left 20 GB on it. With a big GPU job
/// in line for which memory has been kept free before.
fn small_ones_after_the_night(left_behind: bool, with_big: bool) -> usize {
    let mut life = quiet();
    life.ask(|s| s.set_gpu_limit(Some(52_000)));
    let night = exact(&mut life, from("a", job("night", 30_000)));
    if with_big {
        // Memory is all that it waits for, and that is kept free for it.
        let big = life.submit(from("b", on_gpu("big", 28_000)));
        life.pass(16 * MINUTE);
        assert!(life.view(big).entry.job.line.mem_kept_ms.is_some());
    }
    // The GPU is kept for the big one, but this one goes first.
    let first = life.submit(NewJob {
        level: Level::Urgent,
        ..from("c", on_gpu("first", 20_000))
    });
    life.world(|w| w.uses.insert(first, 20_000));
    life.pass(10);
    assert_eq!(life.view(first).entry.job.state, Running);
    if left_behind {
        life.world(|w| {
            let ident = w.new_ident();
            let run = w.runs.iter_mut().find(|r| r.job == first).unwrap();
            run.members.push(Member {
                ident,
                main: false,
                holds_lock: false,
                stubborn: true,
                noticed: true,
                spared: true,
                stray: false,
                mb: 20_000,
                grows_to_mb: 20_000,
            });
            w.uses.remove(&first);
            w.done.insert(first);
        });
        life.pass(10);
        assert_eq!(life.view(first).entry.job.state, Succeeded);
    }
    // From now on only the GPU keeps the big one out.
    life.world(|w| w.done.insert(night));
    life.pass(10);
    let small: Vec<_> = (0..20)
        .map(|n| exact(&mut life, from("d", job(&format!("s{n}"), 3_000))))
        .collect();
    life.pass(11 * HOUR);
    let now_running = running(&life);
    let count = small.iter().filter(|id| now_running.contains(id)).count();
    println!(
        "left behind: {left_behind}, with the big one: {with_big}: {count} small ones run, {} MB are available, the last one: {}",
        life.world(|w| w.available_mb()),
        life.view(small[19]).note
    );
    count
}

#[test]
fn memory_kept_free_is_given_back_when_only_the_gpu_keeps_its_owner_out() {
    let without = small_ones_after_the_night(false, false);
    let with = small_ones_after_the_night(false, true);
    assert!(with + 1 >= without, "{with} instead of {without}");
}

#[test]
fn memory_kept_free_is_given_back_when_the_rest_of_a_gpu_job_keeps_its_owner_out() {
    let without = small_ones_after_the_night(true, false);
    let with = small_ones_after_the_night(true, true);
    assert!(with + 1 >= without, "{with} instead of {without}");
}

#[test]
fn a_job_whose_folder_cannot_be_written_does_not_wait_for_ever_in_silence() {
    let mut life = quiet();
    life.world(|w| w.locked_folders.insert(1));
    life.submit(from("a", job("locked", 40_000)));
    life.submit(from("b", job("good", 30_000)));
    life.pass(24 * HOUR);
    let first = life.view(1);
    assert!(
        first.entry.job.state == Failed || !life.alarms().is_empty(),
        "a day later: {:?}, no alarm; the first: {:?} {:?}; the second: {:?}",
        life.states(),
        first.entry.job.reason,
        first.note,
        life.view(2).note
    );
}

/// `big` needs the GPU and 28 GB. While `first` has the GPU, a job of 30 GB
/// starts that runs all day. Then the GPU is free again. Which of ten jobs of
/// 2 GB, half of them for the GPU, run next to that one eleven hours later?
fn small_ones_after_lending(was_kept_before: bool) -> usize {
    let mut life = quiet();
    life.ask(|s| s.set_gpu_limit(Some(52_000)));
    let night = exact(&mut life, from("a", job("night", 30_000)));
    let mut big = 0;
    if was_kept_before {
        big = life.submit(from("b", on_gpu("big", 28_000)));
        life.pass(16 * MINUTE);
        assert!(life.view(big).entry.job.line.mem_kept_ms.is_some());
    }
    // Even if the GPU is kept for the big one, this one goes first.
    let urgent = NewJob {
        level: Level::Urgent,
        ..from("c", on_gpu("first", 20_000))
    };
    let first = exact(&mut life, urgent);
    life.pass(10);
    assert!(running(&life).contains(&first));
    if !was_kept_before {
        // The same, but it comes only when the GPU is taken already.
        big = life.submit(from("b", on_gpu("big", 28_000)));
        life.pass(16 * MINUTE);
        assert!(life.view(big).entry.job.line.mem_kept_ms.is_none());
    }
    life.world(|w| w.done.insert(night));
    life.pass(10);
    let day = exact(&mut life, from("d", job("day", 30_000)));
    life.pass(10);
    assert!(running(&life).contains(&day), "{}", life.view(day).note);
    life.world(|w| w.done.insert(first));
    life.pass(10);
    let small: Vec<_> = (0..10)
        .map(|n| {
            let new = if n % 2 == 0 { job } else { on_gpu };
            exact(&mut life, from("e", new(&format!("s{n}"), 2_000)))
        })
        .collect();
    life.pass(11 * HOUR);
    let now_running = running(&life);
    let count = small.iter().filter(|id| now_running.contains(id)).count();
    println!(
        "kept before: {was_kept_before}: {now_running:?} run, {} MB are available; the big one: {:?} {}; a small one: {}",
        life.world(|w| w.available_mb()),
        life.view(big).after,
        life.view(big).note,
        life.view(small[0]).note
    );
    count
}

#[test]
fn whoever_borrows_the_memory_does_not_make_everybody_wait_until_it_ends() {
    let without = small_ones_after_lending(false);
    let with = small_ones_after_lending(true);
    assert!(
        with > 0,
        "for eleven hours nothing starts next to it, {without} would without the old claim"
    );
}

/// Memory is kept for the big one. Then somebody comes who goes first, and runs
/// all day. The big one has to wait for that, and the small ones need not.
#[test]
fn whoever_goes_first_and_takes_all_day_does_not_keep_everybody_out() {
    let mut life = quiet();
    let old = exact(&mut life, from("a", job("old", 30_000)));
    let big = exact(&mut life, from("b", job("big", 28_000)));
    life.pass(16 * MINUTE);
    assert!(life.view(big).entry.job.line.mem_kept_ms.is_some());
    let day = exact(
        &mut life,
        NewJob {
            level: Level::Urgent,
            ..from("c", job("day", 30_000))
        },
    );
    life.world(|w| w.done.insert(old));
    life.pass(10);
    assert_eq!(running(&life), [day]);
    for n in 0..20 {
        exact(&mut life, from("d", job(&format!("s{n}"), 3_000)));
    }
    life.pass(HOUR);
    // There are 55 GB in all, and the big one needs 28 of them.
    assert_eq!(running(&life).len(), 1 + 8, "{}", life.view(4).note);
    assert_eq!(life.view(big).after, [day]);
    life.world(|w| w.done.insert(day));
    life.pass(10);
    assert!(running(&life).contains(&big), "{}", life.view(big).note);
}

#[test]
fn a_job_whose_folder_cannot_be_opened_does_not_wait_for_ever_in_silence() {
    let mut life = quiet();
    life.world(|w| w.closed_folders.insert(1));
    life.submit(from("a", job("closed", 40_000)));
    life.submit(from("b", job("good", 30_000)));
    life.pass(24 * HOUR);
    let (first, second) = (life.view(1), life.view(2));
    let alarms = life.alarms();
    assert_eq!(second.entry.job.state, Running);
    life.world(|w| w.done.insert(2));
    life.pass(HOUR);
    assert!(
        life.states() == [Failed, Succeeded],
        "a day later: alarms {alarms:?}; the first: {:?} {:?}; the second: {:?}; an hour after the second has ended: {:?}",
        first.entry.job.reason,
        first.note,
        second.note,
        life.states()
    );
}

/// Minutes until a job of 45 GB that does not use the GPU starts. Jobs of 3 GB
/// that take 20 minutes each come after it, and small urgent GPU jobs of one
/// minute each go first, one at a time. `None`: not within three hours.
fn minutes_until_the_cpu_job_starts(with_a_big_gpu_job_in_front: bool) -> Option<u64> {
    let mut life = quiet();
    life.rules.gpu_slots = Some(1);
    life.ask(|s| s.set_gpu_limit(Some(52_000)));
    let mut small: Vec<_> = (0..24)
        .map(|n| exact(&mut life, from("d", job(&format!("s{n}"), 3_000))))
        .collect();
    life.pass(10);
    let mut minutes = BTreeMap::new();
    for (n, &id) in running(&life).iter().enumerate() {
        minutes.insert(id, n as u64);
    }
    let mut urgent = Vec::new();
    let front = with_a_big_gpu_job_in_front.then(|| life.submit(from("b", on_gpu("gpu", 40_000))));
    let big = life.submit(from("c", job("big", 45_000)));
    for minute in 0..3 * 60 {
        // There are always a few of each in line.
        let waits = |life: &Life, ids: &[JobId]| {
            life.world(|w| {
                ids.iter()
                    .filter(|id| w.ledger[id].job.state == Queued)
                    .count()
            })
        };
        while waits(&life, &small) < 6 {
            let new = job(&format!("s{}", small.len()), 3_000);
            small.push(exact(&mut life, from("d", new)));
        }
        while waits(&life, &urgent) < 2 {
            let new = NewJob {
                level: Level::High,
                ..on_gpu(&format!("g{}", urgent.len()), 100)
            };
            urgent.push(exact(&mut life, from("a", new)));
        }
        life.pass(MINUTE);
        let now_running = running(&life);
        if now_running.contains(&big) {
            return Some(minute);
        }
        for id in now_running {
            let ran = minutes.entry(id).or_insert(0);
            *ran += 1;
            if urgent.contains(&id) || small.contains(&id) && *ran >= 20 {
                life.world(|w| w.done.insert(id));
            }
        }
    }
    let count = |ids: &[JobId]| {
        life.world(|w| {
            ids.iter()
                .filter(|id| w.ledger[id].job.state == Succeeded)
                .count()
        })
    };
    let (done, done_urgent) = (count(&small), count(&urgent));
    println!(
        "after three hours {done} small ones and {done_urgent} urgent ones have ended; the big one: passed {} times, {}; the GPU job in front: {:?}",
        life.view(big).entry.job.line.passed_over,
        life.view(big).note,
        front.map(|id| life.view(id).note)
    );
    None
}

#[test]
fn a_gpu_job_that_lends_its_memory_does_not_take_the_turn_of_the_next_one() {
    let without = minutes_until_the_cpu_job_starts(false);
    let with = minutes_until_the_cpu_job_starts(true);
    assert!(without.is_some(), "it starts if nobody is in front of it");
    assert!(
        with.is_some(),
        "never, instead of after {without:?} minutes"
    );
}

/// If the supervisors of different jobs vanish, that is not held against the
/// jobs. This is the same: it has nothing to do with any of them.
#[test]
fn folders_that_cannot_be_written_do_not_make_the_whole_queue_fail() {
    let mut life = quiet();
    life.world(|w| w.locked_folders.extend(1..=30));
    for n in 0..30 {
        life.submit(from(&format!("{}", n % 3), job(&format!("j{n}"), 1_000)));
    }
    life.pass(MINUTE);
    let failed = life.states().iter().filter(|&&s| s == Failed).count();
    assert!(
        failed < 30,
        "after a minute {failed} of 30 have failed for good, alarms: {:?}; {}",
        life.alarms(),
        life.view(30).entry.job.reason
    );
}
