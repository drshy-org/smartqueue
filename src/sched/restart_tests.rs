//! What is still true after the scheduler, or the whole machine, has started
//! again.

use super::*;

#[path = "mishap_tests.rs"]
mod mishap_tests;

fn gpu(name: &str, need_mb: u64) -> NewJob {
    NewJob {
        uses_gpu: true,
        ..job(name, need_mb)
    }
}

impl Life {
    /// The scheduler is killed at once and started again.
    fn killed(&mut self) {
        self.sched = None;
    }

    /// As the daemon does it: a scheduler that has not been told yet how much
    /// memory the GPU may use.
    fn started_again_as_the_daemon_does(&mut self) {
        let m = &self.machine;
        self.world(|w| {
            w.reaped.clear();
            (w.late_until, w.patience_ms) = (None, u64::MAX);
        });
        let boot = self.world(|w| w.boot_id());
        let parts = Parts {
            exec: m.clone(),
            procs: m.clone(),
            store: m.clone(),
            clock: m.clone(),
            memory: m.clone(),
        };
        let sched = Scheduler::new(parts, &boot, "build", self.rules.clone()).unwrap();
        self.sched = Some(sched);
    }

    fn runs_of(&self, id: JobId) -> u32 {
        self.world(|w| w.ledger[&id].job.last_attempt)
    }
}

/// After a stop because of memory nothing starts before the machine has been
/// calm for 30 seconds.
fn secs_until_it_runs_again(killed_meanwhile: bool) -> u64 {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.pass(2);
    life.squeeze(5_000);
    life.until(20, is(1, Stopping));
    if killed_meanwhile {
        life.killed();
    }
    assert_eq!(life.states(), [Stopping]);
    life.relax();
    life.until(60, |w| w.ledger[&1].job.last_attempt == 2)
}

#[test]
fn a_stop_for_memory_is_followed_by_a_calm_time() {
    let secs = secs_until_it_runs_again(false);
    assert!(secs >= 28, "{secs}");
}

#[test]
fn the_calm_time_after_a_stop_survives_a_new_scheduler() {
    let secs = secs_until_it_runs_again(true);
    assert!(secs >= 28, "started again after only {secs} seconds");
}

/// Five bad readings in a row stop a job, so each of them has to come in time.
#[test]
fn a_question_does_not_put_off_the_next_look_at_the_memory() {
    let mut life = quiet();
    life.submit(job("a", 1_000));
    life.pass(5);
    let mut looks = vec![life.world(|w| w.read_at)];
    let until = life.world(|w| w.now) + 20_000;
    while life.world(|w| w.now) < until {
        // As the daemon does it: a round after each question.
        let rest_ms = life.ask(|s| {
            s.view(1).unwrap();
            let pace = s.tick();
            s.rest_ms(pace)
        });
        let look = life.world(|w| w.read_at);
        if looks.last() != Some(&look) {
            looks.push(look);
        }
        // The next question comes just before the scheduler would look.
        life.world(|w| w.now += (rest_ms.unwrap() - 1).max(1));
    }
    let longest = looks.windows(2).map(|two| two[1] - two[0]).max().unwrap();
    assert!((1_000..=1_100).contains(&longest), "{longest}: {looks:?}");
}

/// Whatever is written after the last look would stay for good.
#[test]
fn a_log_is_cut_once_more_when_nobody_can_write_to_it_any_longer() {
    let mut life = quiet();
    life.submit(job("a", 1_000));
    life.pass(3);
    life.world(|w| w.kill_a_supervisor());
    life.pass(5);
    life.world(|w| w.runs[0].members.clear());
    life.pass(5);
    let cuts: Vec<bool> = life.world(|w| {
        let of_first = w.log_cuts.iter().filter(|(id, n, _)| (*id, *n) == (1, 1));
        of_first.map(|(_, _, in_use)| *in_use).collect()
    });
    assert_eq!(cuts.last(), Some(&false), "{cuts:?}");
}

#[test]
fn a_gpu_job_that_does_not_stop_still_keeps_others_out_after_a_new_start() {
    let mut life = quiet();
    life.world(|w| w.deaf.insert(1));
    life.submit(gpu("a", 1_000));
    life.pass(3);
    life.ask(|s| s.cancel(1, "tests", false)).unwrap();
    life.pass(70);
    life.submit(gpu("b", 1_000));
    life.pass(5);
    assert_eq!(life.states(), [Stopping, Queued]);
    assert_eq!(life.alarms(), ["stuck"]);

    life.killed();
    life.pass(5);
    assert_eq!(life.states(), [Stopping, Queued], "{:?}", life.alarms());
    assert_eq!(life.alarms(), ["stuck"], "it is as stuck as before");
}

/// Job 1 has used the GPU and left something big behind, job 2 waits for that.
fn something_big_left_on_the_gpu() -> Life {
    let mut life = quiet();
    life.submit(gpu("a", 1_000));
    life.ask(|s| s.set_gpu_limit(Some(50_000)));
    life.pass(3);
    // It has opened a terminal in which something big runs, and ends.
    life.world(|w| {
        let ident = w.new_ident();
        w.runs[0].members.push(Member {
            ident,
            main: false,
            holds_lock: false,
            stubborn: false,
            noticed: false,
            spared: true,
            stray: false,
            mb: 0,
            grows_to_mb: 30_000,
        });
        w.done.insert(1);
    });
    life.pass(20);
    life.submit(gpu("b", 15_000));
    life.pass(20);
    // 30 and 15 GB are more than 80 % of 50.
    assert_eq!(life.states(), [Succeeded, Queued]);
    let note = life.view(2).note;
    assert!(note.contains("GPU jobs together would use"), "{note}");
    life
}

#[test]
fn what_a_gpu_job_left_behind_counts_after_a_new_start_once_the_limit_is_known() {
    let mut life = something_big_left_on_the_gpu();
    life.started_again_as_the_daemon_does();
    life.ask(|s| s.set_gpu_limit(Some(50_000)));
    life.pass(60);
    assert_eq!(life.runs_of(2), 0, "it was started: {:?}", life.states());
}

#[test]
fn what_a_gpu_job_left_behind_counts_from_the_first_moment() {
    let mut life = something_big_left_on_the_gpu();
    // Only the scheduler is new, everything else is as it was. The daemon has
    // its first round before the answer of macOS about the limit can arrive.
    life.started_again_as_the_daemon_does();
    life.ask(Scheduler::tick);
    assert_eq!(life.runs_of(2), 0, "it was started: {:?}", life.states());
}

#[test]
fn after_an_ordinary_restart_a_gpu_job_runs_again() {
    let mut life = quiet();
    life.submit(gpu("a", 1_000));
    life.pass(3);
    life.ask(|s| s.shut_down()).unwrap();
    life.killed();
    life.world(World::reboot);
    life.pass(3);
    let job = life.view(1).entry.job;
    assert_eq!(job.state, Running, "{}", job.reason);
}

#[test]
fn an_ordinary_restart_stays_one_if_the_first_scheduler_after_it_is_killed() {
    let mut life = quiet();
    life.submit(gpu("a", 1_000));
    life.pass(3);
    life.ask(|s| s.shut_down()).unwrap();
    life.killed();
    life.world(World::reboot);
    // It has opened the ledger, and that was all.
    life.ask(|_| ());
    life.killed();
    life.pass(3);
    let job = life.view(1).entry.job;
    assert_eq!(job.state, Running, "{}", job.reason);
}

fn smaller_machine(life: &Life) -> Rules {
    let mut rules = life.rules.clone();
    rules.reserve_mb = 30_000;
    assert_eq!(rules.most_mb(), 35_536);
    rules
}

#[test]
fn who_ran_while_the_limit_was_lowered_does_not_wait_for_ever() {
    let mut life = quiet();
    life.submit(job("a", 40_000));
    life.pass(3);
    let rules = smaller_machine(&life);
    life.ask(|s| s.set_rules(rules, None));
    life.ask(|s| s.stop_for_memory(1)).unwrap();
    life.pass(24 * 3_600);
    let view = life.view(1);
    assert_eq!(life.states(), [GaveUp], "{}, {:?}", view.note, view.alarms);
}

#[test]
fn a_lower_limit_counts_even_if_the_ledger_was_busy_just_then() {
    let mut life = quiet();
    life.world(|w| w.outside_mb = 40_000);
    life.submit(job("a", 40_000));
    life.pass(3);
    let rules = smaller_machine(&life);
    life.world(|w| w.disk_full = true);
    life.ask(|s| s.set_rules(rules, None));
    life.pass(1);
    life.world(|w| (w.disk_full, w.outside_mb) = (false, 0));
    life.pass(24 * 3_600);
    let view = life.view(1);
    assert_eq!(life.states(), [GaveUp], "{}, {:?}", view.note, view.alarms);
}

#[test]
fn a_lower_limit_counts_for_whoever_waits_when_the_scheduler_starts() {
    let mut life = quiet();
    life.world(|w| w.outside_mb = 40_000);
    life.submit(job("a", 40_000));
    life.pass(3);
    // The new settings are on disk, and then the scheduler is killed.
    life.rules = smaller_machine(&life);
    life.killed();
    life.world(|w| w.outside_mb = 0);
    life.pass(24 * 3_600);
    let view = life.view(1);
    assert_eq!(life.states(), [GaveUp], "{}, {:?}", view.note, view.alarms);
}

#[test]
fn if_it_stays_unclear_who_holds_the_lock_somebody_is_told() {
    let mut life = quiet();
    life.submit(job("a", 1_000));
    // Nobody knows who that is, and it does not let go.
    life.world(|w| {
        let ident = w.new_ident();
        w.runs.push(Run {
            job: 1,
            n: 0,
            supervisor: None,
            told: false,
            told_by_others: false,
            reached: false,
            force: false,
            members: vec![Member {
                ident,
                main: false,
                holds_lock: true,
                stubborn: true,
                noticed: false,
                spared: false,
                stray: false,
                mb: 0,
                grows_to_mb: 0,
            }],
            start: None,
            refused: None,
            ending: None,
            result: None,
        });
    });
    life.pass(24 * 3_600);
    let view = life.view(1);
    assert!(view.note.contains("not clear"), "{}", view.note);
    assert!(!life.alarms().is_empty(), "nobody is told: {}", view.note);
}

#[test]
fn if_the_files_of_a_run_stay_unreadable_somebody_is_told() {
    let mut life = quiet();
    life.submit(job("a", 1_000));
    life.pass(3);
    life.world(|w| w.unreadable = true);
    life.world(|w| w.done.insert(1));
    life.pass(6 * 3_600);
    let view = life.view(1);
    assert!(view.note.contains("cannot be read"), "{}", view.note);
    assert!(!life.alarms().is_empty(), "nobody is told: {}", view.note);
}

#[test]
fn the_same_request_is_known_even_after_a_retry_with_more_memory() {
    let mut life = quiet();
    let id = life.submit(job("a", 5_000));
    life.pass(3);
    life.ask(|s| s.cancel(1, "tests", false)).unwrap();
    life.until(60, is(1, Cancelled));
    let wish = Retry {
        need_mb: Some(8_000),
        ..Retry::default()
    };
    life.ask(|s| s.retry(1, wish)).unwrap();
    let again = life.try_submit(job("a", 5_000));
    assert_eq!(again.map(|v| v.entry.job.id), Ok(id));
}

#[test]
fn a_run_whose_start_is_written_down_is_stopped_although_the_disk_is_full() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.pass(3);
    assert_eq!(life.states(), [Running]);
    life.world(|w| w.disk_full = true);
    life.pass(3);
    life.squeeze(1_000);
    life.pass(30);
    assert!(life.world(|w| !w.runs[0].is_copy()), "{:?}", life.alarms());
}

#[test]
fn a_run_whose_start_could_not_be_written_down_can_be_stopped_all_the_same() {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.ask(Scheduler::tick);
    // The command starts, and from then on the ledger takes nothing.
    life.world(|w| {
        for _ in 0..6 {
            w.step_everyone();
        }
        assert!(w.runs[0].is_copy());
        w.disk_full = true;
    });
    life.pass(3);
    life.squeeze(1_000);
    life.pass(30);
    assert!(life.world(|w| !w.runs[0].is_copy()), "{:?}", life.alarms());
}

#[test]
fn a_run_that_never_began_does_not_make_us_forget_what_the_job_needs() {
    let mut life = quiet();
    life.submit(job("a", 5_000));
    life.world(|w| w.uses.insert(1, 8_000));
    life.pass(3);
    life.squeeze(1_000);
    life.until(20, is(1, Requeued));
    life.relax();
    assert_eq!(life.world(|w| w.ledger[&1].job.ask_mb), 8_800);
    while life.runs_of(1) == 1 {
        life.ask(Scheduler::tick);
        life.world(|w| w.now += 1_000);
    }
    life.ask(|s| s.cancel(1, "tests", false)).unwrap();
    life.pass(60);
    assert_eq!(life.states(), [Cancelled]);
    let view = life.ask(|s| s.retry(1, Retry::default())).unwrap();
    assert_eq!(view.entry.job.ask_mb, 8_800);
}

/// The real ledger next to the pretended one. Both always have to say the same.
struct Both {
    pretended: Machine,
    real: crate::sqlite::SqliteStore,
    saves: Rc<RefCell<u32>>,
}

fn without_reason(mut entry: Entry) -> Entry {
    entry.job.reason.clear();
    entry
}

impl Both {
    fn compare(&self, id: JobId) {
        let of = |store: &dyn Fn() -> Option<Entry>| store().map(without_reason);
        let real = of(&|| self.real.entry(id).unwrap());
        let pretended = self.pretended.0.borrow().ledger.get(&id).cloned();
        assert_eq!(real, pretended.map(without_reason), "job {id}");
        *self.saves.borrow_mut() += 1;
    }
}

impl Store for Both {
    fn ledger_id(&self) -> &str {
        self.real.ledger_id()
    }
    fn was_late(&self) -> bool {
        self.pretended.was_late()
    }
    fn is_known_again(&mut self) {
        self.pretended.is_known_again();
    }
    fn open_boot(
        &mut self,
        boot_id: &str,
        now_ms: u64,
        now: i64,
        open_book: &mut dyn FnMut(&PreviousBoot, &mut Book),
    ) -> Result<(PreviousBoot, Book), StoreError> {
        let one = self.pretended.open_boot(boot_id, now_ms, now, open_book)?;
        let other = self.real.open_boot(boot_id, now_ms, now, open_book)?;
        assert_eq!(one, other);
        Ok(other)
    }
    fn record_clean_exit(&mut self, boot_id: &str, now: i64) -> Result<(), StoreError> {
        self.pretended.record_clean_exit(boot_id, now)?;
        self.real.record_clean_exit(boot_id, now)
    }
    fn submit(
        &mut self,
        new: &NewJob,
        now: i64,
        write_files: WriteFiles,
    ) -> Result<Submitted, StoreError> {
        self.pretended.submit(new, now, Box::new(|_| Ok(())))?;
        let accepted = self.real.submit(new, now, write_files)?;
        let (Submitted::New(job) | Submitted::Known(job)) = &accepted;
        self.compare(job.id);
        Ok(accepted)
    }
    fn by_request(&self, request_id: &str) -> Result<Option<Job>, StoreError> {
        self.real.by_request(request_id)
    }
    fn save(&mut self, entry: &Entry, event: Option<&Event>, now: i64) -> Result<(), StoreError> {
        self.pretended.save(entry, event, now)?;
        self.real.save(entry, event, now)?;
        self.compare(entry.job.id);
        Ok(())
    }
    fn save_lines(&mut self, lines: &[(JobId, Line)]) -> Result<(), StoreError> {
        self.pretended.save_lines(lines)?;
        self.real.save_lines(lines)?;
        lines.iter().for_each(|(id, _)| self.compare(*id));
        Ok(())
    }
    fn last_numbers(&self) -> Result<(i64, i64), StoreError> {
        let real = self.real.last_numbers()?;
        assert_eq!(real, self.pretended.last_numbers()?);
        Ok(real)
    }
    fn save_book(
        &mut self,
        book: &Book,
        event: Option<&Event>,
        now: i64,
    ) -> Result<(), StoreError> {
        self.pretended.save_book(book, event, now)?;
        self.real.save_book(book, event, now)
    }
    fn alarms(&self) -> Result<Vec<Alarm>, StoreError> {
        let real = self.real.alarms()?;
        assert_eq!(real, self.pretended.alarms()?);
        Ok(real)
    }
    fn save_alarms(
        &mut self,
        alarms: &[Alarm],
        events: &[(Option<JobId>, Event)],
        now: i64,
    ) -> Result<(), StoreError> {
        self.pretended.save_alarms(alarms, events, now)?;
        self.real.save_alarms(alarms, events, now)
    }
    fn unfinished(&self) -> Result<Vec<Entry>, StoreError> {
        let real = self.real.unfinished()?;
        let all = |e: &[Entry]| e.iter().cloned().map(without_reason).collect::<Vec<_>>();
        assert_eq!(all(&real), all(&self.pretended.unfinished()?));
        Ok(real)
    }
    fn entry(&self, id: JobId) -> Result<Option<Entry>, StoreError> {
        self.real.entry(id)
    }
    fn finished(&self, state: Option<State>, limit: u32) -> Result<Vec<Entry>, StoreError> {
        self.real.finished(state, limit)
    }
    fn totals(&self) -> Result<Vec<(State, u64)>, StoreError> {
        self.real.totals()
    }
    fn ended(&self) -> Result<Vec<(JobId, i64)>, StoreError> {
        let real = self.real.ended()?;
        assert_eq!(real, self.pretended.ended()?);
        Ok(real)
    }
    fn forget(&mut self, jobs: &[JobId], before: i64) -> Result<(), StoreError> {
        Store::forget(&mut self.pretended, jobs, before)?;
        self.real.forget(jobs, before)
    }
    fn crashes(&self) -> Result<Crashes, StoreError> {
        let real = self.real.crashes()?;
        assert_eq!(real, self.pretended.crashes()?);
        Ok(real)
    }
    fn save_crashes(&mut self, crashes: &Crashes) -> Result<(), StoreError> {
        self.pretended.save_crashes(crashes)?;
        self.real.save_crashes(crashes)
    }
    fn rebuilt(&self) -> Result<Option<Rebuilt>, StoreError> {
        self.real.rebuilt()
    }
}

#[test]
fn the_real_ledger_says_the_same_as_the_pretended_one() {
    let saves = Rc::new(RefCell::new(0));
    for seed in 1..=12 {
        let dir = crate::testing::TempDir::new("both");
        let home = crate::paths::Home::new(dir.path().to_owned());
        let life = Life::new(seed);
        // It dies only between two steps, so that both have got the same.
        life.world(|w| (w.may_die, w.may_be_slow) = (false, false));
        let m = life.machine.clone();
        let mut sched = None;
        for _ in 0..330 {
            let new = || {
                let parts = Parts {
                    exec: m.clone(),
                    procs: m.clone(),
                    store: Both {
                        pretended: m.clone(),
                        real: crate::sqlite::SqliteStore::open(&home, false).unwrap(),
                        saves: saves.clone(),
                    },
                    clock: m.clone(),
                    memory: m.clone(),
                };
                m.0.borrow_mut().reaped.clear();
                let boot = m.0.borrow().boot_id();
                let mut new = Scheduler::new(parts, &boot, "build", quick_rules()).unwrap();
                new.set_gpu_limit(Some(TOTAL_MB));
                new
            };
            let (what, job) = life.world(|w| {
                let jobs = w.ledger.len() as u64;
                (w.pick(24), w.pick(jobs.max(1)) as JobId + 1)
            });
            let s = sched.get_or_insert_with(new);
            match what {
                0..=2 => {
                    let new = life.world(|w| {
                        let can_stop = !w.roll(3);
                        let need_mb = 200 + w.pick(4_000);
                        let sent_shares = some_shares(w);
                        NewJob {
                            sent_shares,
                            need_mb,
                            stop_mb: (can_stop && w.roll(3)).then(|| need_mb * 5 / 4),
                            remind_secs: w.roll(2).then_some(7),
                            level: Level::ALL[w.pick(4) as usize],
                            can_stop,
                            uses_gpu: w.roll(3),
                            submitted_by: format!("tester {}", w.pick(3)),
                            ..new_job(&format!("r{}", w.pick(10)))
                        }
                    });
                    if life.world(|w| w.ledger.len()) < 6 {
                        let _ = s.submit(new, Box::new(|_, _, _| Ok(())));
                    }
                }
                3 => drop(s.cancel(job, "tests", false)),
                4 => drop(s.stop_for_memory(job)),
                5 | 6 => {
                    life.world(|w| {
                        if w.ledger
                            .get(&job)
                            .is_some_and(|e| e.job.state.is_finished())
                        {
                            w.starts.insert(job, 0);
                        }
                    });
                    drop(s.rerun(job));
                }
                7 => drop(s.set_level(job, Level::ALL[job as usize % 4], "tests")),
                8 => life.world(|w| w.disk_full = !w.disk_full),
                9 => sched = None,
                10 if life.world(|w| w.roll(2)) => {
                    let _ = s.shut_down();
                    sched = None;
                    life.world(World::reboot);
                }
                11 => life.world(|w| w.kill_a_supervisor()),
                12 => life.world(|w| w.outside_mb = w.pick(9_000)),
                13 => {
                    life.world(|w| w.forgets = true);
                    drop(s.gpu_resume(true, "tests"));
                }
                _ => drop(s.tick()),
            }
            life.world(|w| {
                w.now += w.pick(1_500);
                w.step_everyone();
            });
        }
    }
    println!("{} comparisons", saves.borrow());
    assert!(*saves.borrow() > 500);
}

impl Life {
    /// Let time go by even if the scheduler does not survive that. launchd
    /// starts it again after ten seconds, or at once. Returns how often it did.
    fn pass_with_crashes(&mut self, secs: u64) -> u32 {
        let until = self.world(|w| w.now) + secs * 1_000;
        let mut crashes = 0;
        while self.world(|w| w.now) < until {
            let pace = self.with(Scheduler::tick);
            crashes += u32::from(pace.is_none());
            let pause = if self.world(|w| w.mishaps.is_back_at_once) {
                0
            } else {
                10_000
            };
            let step = pace.map_or(pause, |p| p.ms().unwrap_or(1_000));
            self.world(|w| {
                w.now += step;
                w.step_everyone();
            });
        }
        crashes
    }
}

#[test]
fn a_job_that_brings_the_scheduler_down_is_given_up() {
    let mut life = quiet();
    life.world(|w| w.fatal.insert(1));
    life.submit(job("odd", 1_000));
    life.submit(job("good", 1_000));
    let crashes = life.pass_with_crashes(120);
    assert_eq!(crashes, 3);
    assert_eq!(life.states(), [Failed, Running]);
    let kinds = life.alarms();
    assert_eq!(kinds, ["scheduler_crashes"], "it is not its own fault");
    // Somebody has repaired it and wants it to run after all.
    life.world(|w| w.fatal.clear());
    life.ask(|s| s.retry(1, Retry::default())).unwrap();
    life.pass(700);
    assert_eq!(life.states(), [Running, Running]);
    assert!(life.alarms().is_empty(), "{:?}", life.alarms());
}

#[test]
fn if_every_job_brings_it_down_none_is_blamed() {
    let mut life = quiet();
    life.rules.start_pause_secs = 600;
    life.world(|w| w.fatal.extend([1, 2, 3]));
    life.submit(job("a", 1_000));
    life.submit(job("b", 1_000));
    life.submit(job("c", 1_000));
    let crashes = life.pass_with_crashes(3_600);
    // One for the first, one for the second, and then one in ten minutes, and
    // everybody has a turn.
    assert!((6..=8).contains(&crashes), "{crashes}");
    assert_eq!(life.states(), [Requeued, Requeued, Requeued]);
    assert!(life.alarms().contains(&"scheduler_fault".into()));
    let note = life.view(3).note;
    assert!(note.contains("only tries one now and then"), "{note}");
    // A better version of the program is there.
    life.world(|w| w.fatal.clear());
    life.pass_with_crashes(700);
    assert_eq!(life.states(), [Running, Running, Running]);
    assert_eq!(life.alarms(), Vec::<String>::new());
}

#[test]
fn ending_it_properly_while_a_job_starts_is_nobodys_fault() {
    for restart_of_the_machine in [false, true] {
        let mut life = quiet();
        life.submit(job("a", 1_000));
        for _ in 0..5 {
            life.world(|w| w.fatal.insert(1));
            while life.with(Scheduler::tick).is_some() {
                life.world(|w| w.now += 1_000);
            }
            life.world(|w| w.fatal.clear());
            if restart_of_the_machine {
                life.world(World::reboot);
            } else {
                let (boot, now) = life.world(|w| (w.boot_id(), w.now as i64));
                life.machine.record_clean_exit(&boot, now).unwrap();
            }
            life.killed();
            // Long enough for the pause after a start that did not work.
            life.world(|w| w.now += 60_000);
        }
        life.pass(100);
        assert_eq!(life.states(), [Running]);
        assert_eq!(life.world(|w| w.ledger[&1].job.start_failures), 0);
        assert!(life.alarms().is_empty(), "{:?}", life.alarms());
    }
}

#[test]
fn a_job_without_its_files_fails_and_says_why() {
    let mut life = quiet();
    life.world(|w| {
        w.outside_mb = 60_000;
        w.without_files.insert(1);
    });
    life.submit(job("a", 10_000));
    life.pass(5);
    assert_eq!(life.states(), [Queued]);
    life.world(|w| w.outside_mb = 0);
    life.pass(5);
    assert_eq!(life.states(), [Failed]);
    assert!(life.world(|w| w.runs.is_empty()), "nothing was started");
    let entry = life.view(1).entry;
    assert!(entry.job.reason.contains("submit it again"));
    assert_eq!(entry.attempt.unwrap().exit_code, None);
}

#[test]
fn one_odd_job_does_not_keep_the_others_waiting() {
    let mut life = quiet();
    life.submit(job("odd", 1_000));
    life.pass(3);
    life.submit(job("good", 1_000));
    // Only what the ledger says about this one makes no sense.
    life.ask(|s| {
        s.survives_faults = true;
        s.live.get_mut(&1).unwrap().entry.job.state = Succeeded;
        s.live.get_mut(&1).unwrap().entry.job.reason = "finished".into();
    });
    life.pass(5);
    assert_eq!(life.world(|w| w.ledger[&2].job.state), Running);
}

#[test]
fn several_jobs_that_start_together_do_not_all_fail() {
    for jobs in [1, 2, 5, 20] {
        let mut life = quiet();
        life.world(|w| {
            w.fatal_later = true;
            w.fatal.extend(1..=jobs);
        });
        for n in 1..=jobs {
            life.submit(job(&format!("j{n}"), 500));
        }
        life.pass_with_crashes(300);
        let count = |life: &Life, state| {
            let states = life.states();
            states.into_iter().filter(|&s| s == state).count()
        };
        assert!(count(&life, Failed) <= 1, "{jobs}: {:?}", life.states());
        assert_eq!(count(&life, Running), 0);
        life.world(|w| w.fatal.clear());
        life.pass_with_crashes(700);
        let failed = count(&life, Failed);
        assert_eq!(count(&life, Running) + failed, jobs as usize);
        assert!(life.alarms().is_empty(), "{:?}", life.alarms());
    }
}

// ---- Faults of the scheduler itself: who is blamed, and how long it takes.

/// Somebody unknown holds the lock of a job and leaves no trace, such as a
/// supervisor that hangs before it has written anything.
fn hold_the_lock_of(life: &Life, id: JobId) {
    life.world(|w| {
        let ident = w.new_ident();
        w.runs.push(Run {
            job: id,
            n: 0,
            supervisor: None,
            told: false,
            told_by_others: false,
            reached: false,
            force: false,
            members: vec![Member {
                ident,
                main: false,
                holds_lock: true,
                stubborn: true,
                noticed: false,
                spared: false,
                stray: false,
                mb: 0,
                grows_to_mb: 0,
            }],
            start: None,
            refused: None,
            ending: None,
            result: None,
        });
    });
}

#[test]
fn two_odd_jobs_do_not_keep_all_the_others_out_for_ever() {
    let mut life = quiet();
    life.world(|w| w.fatal.extend([1, 2]));
    for name in ["odd", "odd too", "good", "good too"] {
        life.submit(NewJob {
            submitted_by: name.into(),
            ..job(name, 1_000)
        });
    }
    let crashes = life.pass_with_crashes(24 * 3_600);
    let tried: Vec<u32> = (1..=4).map(|id| life.runs_of(id)).collect();
    println!(
        "{crashes} crashes, runs tried: {tried:?}, {:?}",
        life.alarms()
    );
    assert_eq!(
        life.states()[2..],
        [Running, Running],
        "a day later, {crashes} crashes, runs tried: {tried:?}, job 3 says: {}",
        life.view(3).note
    );
}

#[test]
fn a_start_that_stays_unclear_keeps_nobody_else_out() {
    for crashed_before in [false, true] {
        let mut life = quiet();
        if crashed_before {
            life.world(|w| w.fatal.insert(1));
        }
        for name in ["first", "unclear", "good"] {
            life.submit(job(name, 1_000));
        }
        hold_the_lock_of(&life, 2);
        life.pass_with_crashes(24 * 3_600);
        let view = life.view(3);
        assert_eq!(
            view.entry.job.state,
            Running,
            "a day later, crashed once before: {crashed_before}, {:?}, alarms {:?}, note: {:?}",
            life.states(),
            life.alarms(),
            view.note
        );
    }
}

#[test]
fn an_ordinary_end_is_one_although_the_disk_was_slow_just_before() {
    for slow in [false, true] {
        let mut life = quiet();
        life.submit(gpu("a", 1_000));
        life.pass(3);
        assert_eq!(life.states(), [Running]);
        if slow {
            // One line takes three seconds, and two are waited for.
            life.world(|w| w.slow_save_ms = 3_000);
            let answer = life.ask(|s| s.set_level(1, Level::High, "tests"));
            assert_eq!(answer.err(), Some(Refusal::Slow));
            life.world(|w| w.slow_save_ms = 0);
            life.ask(Scheduler::tick);
            // Now the disk has done it, and macOS asks everybody to end.
            life.world(|w| w.now += 1_500);
        }
        let ended = life.ask(|s| s.shut_down());
        life.killed();
        life.world(World::reboot);
        life.pass(3);
        let job = life.view(1).entry.job;
        assert_eq!(
            job.state, Running,
            "slow: {slow}, the end: {ended:?}, reason: {}",
            job.reason
        );
    }
}

#[test]
fn a_slow_ledger_is_not_the_fault_of_a_job() {
    let mut life = quiet();
    life.world(|w| w.outside_mb = 60_000);
    life.submit(job("a", 10_000));
    life.pass(5);
    let mut failures = Vec::new();
    for n in 1..=3 {
        // There is room, and just now a line takes three seconds.
        life.world(|w| {
            (w.outside_mb, w.slow_save_ms) = (0, 3_000);
            w.now += 1_000;
        });
        life.ask(Scheduler::tick);
        assert_eq!(life.runs_of(1), n);
        assert!(life.world(|w| w.runs.is_empty()), "nothing was started");
        // The disk has done it, but the room is gone again.
        life.world(|w| {
            (w.outside_mb, w.slow_save_ms) = (60_000, 0);
            w.now += 1_500;
        });
        life.pass(5);
        failures.push(life.world(|w| w.ledger[&1].job.start_failures));
    }
    life.world(|w| w.outside_mb = 0);
    life.pass(60);
    let job = life.view(1).entry.job;
    assert_eq!(job.state, Running, "{failures:?}, {}", job.reason);
}

/// Seconds until somebody is asked to stop once memory runs out, while 30
/// small jobs end and one line of the ledger takes so long.
fn told_while_others_end(line_ms: u64) -> u64 {
    let mut life = quiet();
    for n in 0..30 {
        life.submit(job(&format!("small {n}"), 500));
    }
    life.submit(job("big", 10_000));
    life.pass(20);
    assert_eq!(life.states(), [Running; 31]);
    let begun = life.world(|w| {
        w.done.extend(1..=30);
        w.slow_save_ms = line_ms;
        w.now
    });
    life.squeeze(1_000);
    life.until(300, |w| w.first_told_at.is_some());
    life.world(|w| w.first_told_at.unwrap() - begun) / 1_000
}

#[test]
fn a_slow_disk_does_not_keep_us_from_looking_at_the_memory() {
    let (quick, slow) = (told_while_others_end(0), told_while_others_end(1_500));
    assert!(
        slow <= quick + 10,
        "usually after {quick} s, with a slow disk after {slow} s"
    );
}

#[test]
fn a_slow_disk_does_not_make_a_round_so_long_that_the_watchdog_bites() {
    let mut life = quiet();
    life.rules.max_unfinished = 1_000;
    for n in 0..50 {
        life.submit(job(&format!("j{n}"), 1_000));
    }
    life.pass(20);
    assert_eq!(life.states(), [Running; 50]);
    // All end at about the same time, and every line takes longer than usual,
    // but less than what counts as too long.
    life.world(|w| {
        w.done.extend(1..=50);
        w.slow_save_ms = 1_500;
    });
    let mut longest = 0;
    for _ in 0..20 {
        let begun = life.world(|w| w.now);
        life.ask(Scheduler::tick);
        longest = longest.max(life.world(|w| w.now) - begun);
        life.world(|w| w.now += 1_000);
    }
    assert!(longest < 60_000, "nobody looked for {longest} ms");
}

#[test]
fn a_job_that_cannot_be_measured_does_not_end_the_scheduler() {
    let mut life = quiet();
    for name in ["odd", "good"] {
        life.submit(job(name, 1_000));
    }
    life.pass(3);
    assert_eq!(life.states(), [Running, Running]);
    life.world(|w| {
        w.unmeasurable.insert(1);
        w.done.insert(2);
    });
    // launchd starts it again and again.
    let mut ends = 0;
    for _ in 0..5 {
        life.killed();
        ends += u32::from(
            catch_unwind(AssertUnwindSafe(|| {
                life.ask(|s| s.survives_faults = true);
                for _ in 0..3 {
                    life.ask(Scheduler::tick);
                    life.world(|w| w.now += 1_000);
                }
            }))
            .is_err(),
        );
        life.world(|w| w.now += 10_000);
    }
    assert_eq!(
        ends,
        0,
        "states {:?}, alarms {:?}",
        life.states(),
        life.alarms()
    );
}

/// Seconds until somebody is asked to stop once memory runs out.
fn told_after_a_fault(faulty: bool) -> u64 {
    let mut life = quiet();
    life.submit(job("a", 10_000));
    life.submit(job("b", 10_000));
    life.pass(5);
    life.ask(|s| {
        s.survives_faults = true;
        let now = s.clock.elapsed_ms();
        let live = s.live.get_mut(&2).unwrap();
        // One look at it has gone wrong, for whatever reason.
        live.fault = faulty.then(|| ("this program has a fault: x".into(), now));
    });
    let begun = life.world(|w| w.now);
    life.squeeze(3_000);
    life.until(300, |w| w.first_told_at.is_some());
    println!("{:?}", life.states());
    life.world(|w| w.first_told_at.unwrap() - begun) / 1_000
}

#[test]
fn a_fault_of_one_job_does_not_delay_the_rescue_of_the_machine() {
    let usual = told_after_a_fault(false);
    let after_a_fault = told_after_a_fault(true);
    assert!(
        after_a_fault <= usual + 5,
        "usually after {usual} s, after a fault only after {after_a_fault} s"
    );
}

#[test]
fn an_alarm_about_crashes_ends_although_there_is_nothing_to_do() {
    let mut life = quiet();
    for _ in 0..4 {
        life.killed();
        life.ask(Scheduler::tick);
        life.world(|w| w.now += 10_000);
    }
    assert_eq!(life.alarms(), ["scheduler_crashes"]);
    let pace = life.ask(Scheduler::tick);
    // The daemon looks again after so long, or if somebody asks something.
    life.world(|w| w.now += pace.ms().unwrap_or(50 * 60_000).max(50 * 60_000));
    if pace.ms().is_some() {
        life.ask(Scheduler::tick);
    }
    let machine = life.ask(Scheduler::machine);
    assert!(machine.alarms.is_empty(), "{pace:?}, {:?}", machine.alarms);
}

#[test]
fn one_odd_job_among_many_is_the_only_one_that_fails() {
    for later in [false, true] {
        for odd in 1..=10 {
            let mut life = quiet();
            life.world(|w| {
                w.fatal_later = later;
                w.fatal.insert(odd);
            });
            for n in 1..=10 {
                life.submit(job(&format!("j{n}"), 1_000));
            }
            life.pass_with_crashes(900);
            for (state, id) in life.states().into_iter().zip(1..) {
                let expected = if id == odd { Failed } else { Running };
                assert_eq!(state, expected, "job {id}, odd is {odd}, later: {later}");
            }
        }
    }
}

#[test]
fn a_job_that_cannot_be_measured_is_not_stopped_for_a_limit_that_it_is_below() {
    let mut life = quiet();
    // It has asked for 10 GB and is to be stopped above 12.5 GB.
    let id = life.submit(NewJob {
        stop_mb: Some(12_500),
        ..gpu("a", 10_000)
    });
    life.world(|w| w.uses.insert(id, 11_500));
    life.ask(|s| s.survives_faults = true);
    life.pass(10);
    assert_eq!(life.states(), [Running]);
    // One look at its memory goes wrong. It still uses as much as before.
    life.world(|w| w.unmeasurable.insert(id));
    life.pass(3);
    life.world(|w| w.unmeasurable.clear());
    life.pass(120);
    let view = life.view(id);
    assert_eq!(
        view.entry.job.state, Running,
        "it has never used more than 11500 MB: {}",
        view.entry.job.reason
    );
}

/// Seconds until somebody is asked to stop once memory runs out, while a GPU
/// job that was cancelled takes hours to end, and looking for its processes
/// takes so long.
fn told_next_to_one_that_lingers(look_ms: u64) -> Option<u64> {
    let mut life = quiet();
    life.submit(NewJob {
        can_stop: false,
        ..job("first", 5_000)
    });
    let lingers = life.submit(gpu("lingers", 5_000));
    let victim = life.submit(job("victim", 10_000));
    life.pass(10);
    life.world(|w| w.runs[1].members[0].stubborn = true);
    life.ask(|s| s.cancel(lingers, "tests", false)).unwrap();
    life.pass(5 * 60);
    assert_eq!(life.states(), [Running, Stopping, Running]);
    let begun = life.world(|w| {
        w.slow_looks.insert(lingers, look_ms);
        w.first_told_at = None;
        w.now
    });
    life.squeeze(1_000);
    for _ in 0..600 {
        life.pass(1);
        let told = life.world(|w| w.runs.iter().any(|r| r.job == victim && r.told));
        if told {
            return Some((life.world(|w| w.now) - begun) / 1_000);
        }
    }
    println!(
        "{:?}, {:?}",
        life.states(),
        life.view(victim).entry.job.reason
    );
    None
}

#[test]
fn one_that_takes_hours_to_stop_does_not_keep_the_next_one_from_being_told() {
    let quick = told_next_to_one_that_lingers(0);
    let slow = told_next_to_one_that_lingers(1_100);
    assert!(
        slow.is_some_and(|secs| secs <= quick.unwrap() + 30),
        "usually after {quick:?} s, if one look takes 1.1 s after {slow:?} s"
    );
}

#[test]
fn one_that_takes_hours_to_stop_does_not_keep_us_from_seeing_who_has_ended() {
    let mut life = quiet();
    let lingers = life.submit(gpu("lingers", 5_000));
    let other = life.submit(job("other", 40_000));
    life.pass(10);
    life.world(|w| {
        w.runs[0].members[0].stubborn = true;
        w.slow_looks.insert(lingers, 1_100);
    });
    life.ask(|s| s.cancel(lingers, "tests", false)).unwrap();
    life.pass(30);
    let next = life.submit(job("next", 40_000));
    life.world(|w| w.done.insert(other));
    life.pass(3_600);
    assert_eq!(
        life.states(),
        [Stopping, Succeeded, Running],
        "an hour after job {other} has ended; job {next}: {}",
        life.view(next).note
    );
}

#[test]
fn other_rules_and_a_slow_disk_do_not_keep_us_busy_for_a_minute() {
    let mut life = quiet();
    life.world(|w| w.outside_mb = 40_000);
    for n in 0..100 {
        life.submit(job(&format!("j{n}"), 50_000));
    }
    life.pass(5);
    // Every line takes longer than usual, but less than what counts as long.
    life.world(|w| w.slow_save_ms = 900);
    let rules = Rules {
        reserve_mb: 20_000,
        ..life.rules.clone()
    };
    let begun = life.world(|w| w.now);
    life.ask(|s| s.set_rules(rules, None));
    let took = life.world(|w| w.now) - begun;
    assert!(took < 60_000, "nobody looked for {took} ms");
}

/// The scheduler ends in the moment after a start for which nothing could be
/// written into the folder of the job.
#[test]
fn a_locked_folder_and_a_new_scheduler_do_not_keep_a_job_for_ever() {
    for clean in [true, false] {
        let mut life = quiet();
        life.world(|w| w.locked_folders.insert(1));
        life.submit(job("locked", 40_000));
        life.ask(Scheduler::tick);
        assert_eq!(life.runs_of(1), 1, "it has been tried");
        if clean {
            life.ask(|s| s.shut_down()).unwrap();
        }
        life.killed();
        life.submit(job("good", 30_000));
        life.pass(24 * 3_600);
        let (first, second) = (life.view(1), life.view(2));
        let alarms = life.alarms();
        assert_eq!(second.entry.job.state, Running, "clean: {clean}");
        life.world(|w| w.done.insert(2));
        life.pass(3_600);
        assert!(
            life.states() == [Failed, Succeeded],
            "clean: {clean}; a day later: alarms {alarms:?}; the first: {:?} {:?}, runs: {}; the second: {:?}; an hour after the second has ended: {:?}",
            first.entry.job.reason,
            first.note,
            first.entry.job.last_attempt,
            second.note,
            life.states()
        );
    }
}

/// Whatever is written after the last look would stay for good, also if the
/// job itself has ended long ago.
#[test]
fn a_log_is_cut_once_more_when_what_was_left_behind_is_gone() {
    let mut life = quiet();
    life.submit(gpu("a", 1_000));
    life.pass(3);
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
            mb: 10,
            grows_to_mb: 10,
        });
        w.done.insert(1);
    });
    life.pass(60);
    let view = life.view(1);
    assert_eq!(view.entry.job.state, Succeeded);
    assert!(view.entry.job.left_behind);
    life.world(|w| w.runs[0].members.clear());
    life.pass(60);
    assert!(!life.world(|w| w.ledger[&1].job.left_behind));
    let cuts: Vec<bool> = life.world(|w| w.log_cuts.iter().map(|(_, _, used)| *used).collect());
    assert_eq!(cuts.last(), Some(&false), "{cuts:?}");
}

#[test]
fn a_job_that_cannot_be_measured_is_not_stopped_in_place_of_one_far_over() {
    let mut life = quiet();
    // 15 % more than it said, which is within what is tolerated.
    let honest = life.submit(job("honest", 10_000));
    life.world(|w| w.uses.insert(honest, 11_500));
    // 40 % more.
    let greedy = life.submit(job("greedy", 5_000));
    life.world(|w| w.uses.insert(greedy, 7_000));
    life.ask(|s| s.survives_faults = true);
    life.pass(60);
    assert_eq!(life.states(), [Running, Running]);
    life.world(|w| w.unmeasurable.insert(honest));
    life.pass(3);
    life.squeeze(3_000);
    life.until(60, |w| w.runs.iter().any(|r| r.told));
    let told: Vec<JobId> = life.world(|w| {
        let told = w.runs.iter().filter(|r| r.told);
        told.map(|r| r.job).collect()
    });
    assert_eq!(
        told,
        [greedy],
        "job {honest} has never used more than 11500 MB"
    );
}
