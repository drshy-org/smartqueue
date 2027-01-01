//! A ledger that never keeps the scheduler waiting for long.
//!
//! A drive that is busy with something else can take many seconds to store a
//! single line. Meanwhile memory may run out, and somebody has to notice. So
//! the ledger lives in a thread of its own, and whoever asks it for something
//! only waits for so long.
//!
//! What was asked for is not taken back then, and may still be done later. So
//! after [`StoreError::Slow`] nobody knows what is in the ledger. Nothing more
//! is saved until it has been read again.

use std::cell::{Cell, OnceCell, RefCell};
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::core::crashes::Crashes;
use crate::core::gpu::Book;
use crate::core::load::RunLoad;
use crate::core::model::{Job, JobId, Line, State};
use crate::ports::{
    Alarm, Entry, Event, NewJob, PreviousBoot, Rebuilt, Records, Store, StoreError, Submitted,
    WriteFiles,
};

type Work = Box<dyn FnOnce() + Send>;

/// After a write that has failed and took [`LONG`] or longer, others get only
/// so long, until some time has passed.
const TIRED: Duration = Duration::from_secs(10);
const LONG: Duration = Duration::from_secs(1);
const SHORT: Duration = Duration::from_millis(200);

pub struct Patient<S> {
    store: Arc<Mutex<S>>,
    ledger_id: String,
    work: Sender<Work>,
    patience: Duration,
    /// Nobody waits for us any more, so wait even for what was late.
    no_hurry: bool,
    /// When a write took too long. For a while nobody waits that long again:
    /// each time nobody would look at the memory meanwhile.
    tired: Cell<Option<Instant>>,
    late: RefCell<Late>,
    broken: OnceCell<String>,
}

enum Late {
    No,
    /// Tells when the request that took too long is done.
    Still(Receiver<()>),
    /// It is done, but nobody has looked what has become of it.
    Unread,
}

fn lock<S>(store: &Mutex<S>) -> MutexGuard<'_, S> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A scheduler of which only a part is left is of no use, and launchd starts
/// another one.
pub struct EndTogether;

impl Drop for EndTogether {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // SAFETY: always is.
            unsafe { libc::_exit(1) };
        }
    }
}

impl<S: Store + Send + 'static> Patient<S> {
    pub fn new(store: S, patience: Duration) -> io::Result<Self> {
        let (work, inbox) = channel::<Work>();
        std::thread::Builder::new()
            .name("ledger".into())
            .spawn(move || {
                let _guard = EndTogether;
                for work in inbox {
                    work();
                }
            })?;
        Ok(Patient {
            ledger_id: store.ledger_id().to_owned(),
            store: Arc::new(Mutex::new(store)),
            work,
            patience,
            no_hurry: false,
            tired: Cell::new(None),
            late: RefCell::new(Late::No),
            broken: OnceCell::new(),
        })
    }

    fn read<T: Send + 'static>(
        &self,
        what: impl FnOnce(&mut S) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        self.ask(self.patience, what)
    }

    fn ask<T: Send + 'static>(
        &self,
        patience: Duration,
        what: impl FnOnce(&mut S) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        let mut late = self.late.borrow_mut();
        if let Late::Still(done) = &*late {
            let is_late = if self.no_hurry {
                done.recv_timeout(patience) == Err(RecvTimeoutError::Timeout)
            } else {
                done.try_recv() == Err(TryRecvError::Empty)
            };
            if is_late {
                return Err(StoreError::Slow);
            }
            *late = Late::Unread;
        }
        let (tell, answer) = channel();
        let (over, done) = channel();
        let store = self.store.clone();
        let work = move || {
            let result = what(&mut lock(&store));
            let _ = tell.send(result);
            let _ = over.send(());
        };
        let ended = |_| StoreError::CannotSave("whoever writes the ledger has ended".into());
        self.work.send(Box::new(work)).map_err(|_| ended(()))?;
        match answer.recv_timeout(patience) {
            Ok(result) => {
                if let Err(StoreError::Broken(why)) = &result {
                    let _ = self.broken.set(why.clone());
                }
                result
            }
            Err(RecvTimeoutError::Timeout) => {
                *late = Late::Still(done);
                Err(StoreError::Slow)
            }
            Err(RecvTimeoutError::Disconnected) => Err(ended(())),
        }
    }

    fn write<T: Send + 'static>(
        &self,
        what: impl FnOnce(&mut S) -> Result<T, StoreError> + Send + 'static,
    ) -> Result<T, StoreError> {
        if self.was_late() {
            return Err(StoreError::Slow);
        }
        let is_tired = self.tired.get().is_some_and(|at| at.elapsed() < TIRED);
        let patience = if is_tired && !self.no_hurry {
            self.patience.min(SHORT)
        } else {
            self.patience
        };
        let begun = Instant::now();
        let result = self.ask(patience, what);
        // A drive that is always slow, but not too slow, is no reason to give up
        // sooner. SQLite itself gives up after a while if somebody else has
        // the ledger.
        if !is_tired && result.is_err() && begun.elapsed() >= self.patience.min(LONG) {
            self.tired.set(Some(begun));
        }
        result
    }
}

impl<S: Store + Send + 'static> Store for Patient<S> {
    fn ledger_id(&self) -> &str {
        &self.ledger_id
    }

    fn was_late(&self) -> bool {
        !matches!(*self.late.borrow(), Late::No)
    }

    fn is_known_again(&mut self) {
        let late = self.late.get_mut();
        if matches!(late, Late::Unread) {
            *late = Late::No;
        }
    }

    fn set_patience(&mut self, ms: u64) {
        self.patience = Duration::from_millis(ms);
    }

    fn no_hurry(&mut self, ms: u64) {
        self.set_patience(ms);
        self.no_hurry = true;
    }

    /// Only at the start, when there is nothing else to look after yet.
    fn open_boot(
        &mut self,
        boot_id: &str,
        now_ms: u64,
        now: i64,
        open_book: &mut dyn FnMut(&PreviousBoot, &mut Book),
    ) -> Result<(PreviousBoot, Book), StoreError> {
        lock(&self.store).open_boot(boot_id, now_ms, now, open_book)
    }

    fn record_clean_exit(&mut self, boot_id: &str, now: i64) -> Result<(), StoreError> {
        let boot_id = boot_id.to_owned();
        self.write(move |s| s.record_clean_exit(&boot_id, now))
    }

    fn submit(
        &mut self,
        new: &NewJob,
        now: i64,
        write_files: WriteFiles,
    ) -> Result<Submitted, StoreError> {
        let new = new.clone();
        self.write(move |s| s.submit(&new, now, write_files))
    }

    fn by_request(&self, request_id: &str) -> Result<Option<Job>, StoreError> {
        let request_id = request_id.to_owned();
        self.read(move |s| s.by_request(&request_id))
    }

    fn save(&mut self, entry: &Entry, event: Option<&Event>, now: i64) -> Result<(), StoreError> {
        let (entry, event) = (entry.clone(), event.cloned());
        self.write(move |s| s.save(&entry, event.as_ref(), now))
    }

    fn save_lines(&mut self, lines: &[(JobId, Line)]) -> Result<(), StoreError> {
        let lines = lines.to_vec();
        self.write(move |s| s.save_lines(&lines))
    }

    fn last_numbers(&self) -> Result<(i64, i64), StoreError> {
        self.read(|s| s.last_numbers())
    }

    fn save_book(
        &mut self,
        book: &Book,
        event: Option<&Event>,
        now: i64,
    ) -> Result<(), StoreError> {
        let (book, event) = (book.clone(), event.cloned());
        self.write(move |s| s.save_book(&book, event.as_ref(), now))
    }

    fn alarms(&self) -> Result<Vec<Alarm>, StoreError> {
        self.read(|s| s.alarms())
    }

    fn save_alarms(
        &mut self,
        alarms: &[Alarm],
        events: &[(Option<JobId>, Event)],
        now: i64,
    ) -> Result<(), StoreError> {
        let (alarms, events) = (alarms.to_vec(), events.to_vec());
        self.write(move |s| s.save_alarms(&alarms, &events, now))
    }

    fn unfinished(&self) -> Result<Vec<Entry>, StoreError> {
        self.read(|s| s.unfinished())
    }

    fn entry(&self, id: JobId) -> Result<Option<Entry>, StoreError> {
        self.read(move |s| s.entry(id))
    }

    fn finished(&self, state: Option<State>, limit: u32) -> Result<Vec<Entry>, StoreError> {
        self.read(move |s| s.finished(state, limit))
    }

    fn totals(&self) -> Result<Vec<(State, u64)>, StoreError> {
        self.read(|s| s.totals())
    }

    fn ended(&self) -> Result<Vec<(JobId, i64)>, StoreError> {
        self.read(|s| s.ended())
    }

    fn forget(&mut self, jobs: &[JobId], before: i64) -> Result<(), StoreError> {
        let jobs = jobs.to_vec();
        self.write(move |s| s.forget(&jobs, before))
    }

    fn crashes(&self) -> Result<Crashes, StoreError> {
        self.read(|s| s.crashes())
    }

    fn save_crashes(&mut self, crashes: &Crashes) -> Result<(), StoreError> {
        let crashes = crashes.clone();
        self.write(move |s| s.save_crashes(&crashes))
    }

    fn rebuilt(&self) -> Result<Option<Rebuilt>, StoreError> {
        self.read(|s| s.rebuilt())
    }

    fn is_broken(&self) -> Option<String> {
        self.broken.get().cloned()
    }
}

impl<S: Records + Store + Send + 'static> Records for Patient<S> {
    fn save_load(&mut self, job: JobId, n: u32, load: &RunLoad) -> Result<(), StoreError> {
        let load = load.clone();
        self.write(move |s| s.save_load(job, n, &load))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::paths::Home;
    use crate::sqlite::SqliteStore;
    use crate::testing::TempDir;

    const PATIENCE: Duration = Duration::from_millis(200);

    fn event(text: &str) -> (Option<JobId>, Event) {
        let text = text.to_owned();
        (None, Event { kind: "test", text })
    }

    #[test]
    fn a_slow_drive_holds_nobody_up_and_is_not_forgotten() {
        let folder = TempDir::new("patient");
        let store = SqliteStore::open(&Home::new(folder.path().to_owned()), false).unwrap();
        let mut patient = Patient::new(store, PATIENCE).unwrap();
        let alarm = |text: &str| Alarm {
            kind: "test".into(),
            job: None,
            text: text.into(),
            since: 1,
        };
        patient
            .save_alarms(&[alarm("before")], &[event("1")], 1)
            .unwrap();

        // Whoever holds the lock is as good as a drive that does not answer.
        let store = patient.store.clone();
        let held = lock(&store);
        let begun = Instant::now();
        let late = patient.save_alarms(&[alarm("during")], &[event("2")], 2);
        assert!(matches!(late, Err(StoreError::Slow)), "{late:?}");
        assert!(begun.elapsed() < Duration::from_secs(2));
        // The next one does not even wait.
        let begun = Instant::now();
        for _ in 0..50 {
            assert!(matches!(patient.alarms(), Err(StoreError::Slow)));
        }
        assert!(begun.elapsed() < PATIENCE);

        drop(held);
        let alarms = loop {
            match patient.alarms() {
                Ok(alarms) => break alarms,
                Err(StoreError::Slow) => std::thread::sleep(Duration::from_millis(5)),
                Err(other) => panic!("{other}"),
            }
        };
        assert_eq!(alarms, [alarm("during")], "it was done in the end");
        // Whoever saves without having looked could undo what was done.
        let blind = patient.save_alarms(&[alarm("after")], &[event("3")], 3);
        assert!(matches!(blind, Err(StoreError::Slow)), "{blind:?}");
        assert!(patient.was_late());
        patient.is_known_again();
        assert!(!patient.was_late());
        patient
            .save_alarms(&[alarm("after")], &[event("3")], 3)
            .unwrap();
        assert_eq!(patient.alarms().unwrap(), [alarm("after")]);
    }
    #[test]
    fn whoever_was_slow_a_moment_ago_gets_less_time() {
        let folder = TempDir::new("tired");
        let store = SqliteStore::open(&Home::new(folder.path().to_owned()), false).unwrap();
        let mut patient = Patient::new(store, Duration::from_millis(1_200)).unwrap();
        let store = patient.store.clone();
        let mut took = Vec::new();
        for _ in 0..3 {
            let held = lock(&store);
            let begun = Instant::now();
            let late = patient.save_alarms(&[], &[event("late")], 1);
            assert!(matches!(late, Err(StoreError::Slow)), "{late:?}");
            took.push(begun.elapsed().as_millis());
            drop(held);
            while patient.alarms().is_err() {
                std::thread::sleep(Duration::from_millis(5));
            }
            patient.is_known_again();
        }
        assert!(took[0] >= 1_200, "{took:?}");
        assert!(took[1] < 700 && took[2] < 700, "{took:?}");
    }

    /// A ledger on a drive that takes that long for each change.
    struct OnSlowDrive(SqliteStore, Duration);

    impl OnSlowDrive {
        fn change(&mut self) -> &mut SqliteStore {
            std::thread::sleep(self.1);
            &mut self.0
        }
    }

    impl Store for OnSlowDrive {
        fn ledger_id(&self) -> &str {
            self.0.ledger_id()
        }
        fn open_boot(
            &mut self,
            boot_id: &str,
            now_ms: u64,
            now: i64,
            open_book: &mut dyn FnMut(&PreviousBoot, &mut Book),
        ) -> Result<(PreviousBoot, Book), StoreError> {
            self.0.open_boot(boot_id, now_ms, now, open_book)
        }
        fn record_clean_exit(&mut self, boot_id: &str, now: i64) -> Result<(), StoreError> {
            self.change().record_clean_exit(boot_id, now)
        }
        fn submit(
            &mut self,
            new: &NewJob,
            now: i64,
            write_files: WriteFiles,
        ) -> Result<Submitted, StoreError> {
            self.change().submit(new, now, write_files)
        }
        fn by_request(&self, request_id: &str) -> Result<Option<Job>, StoreError> {
            self.0.by_request(request_id)
        }
        fn save(
            &mut self,
            entry: &Entry,
            event: Option<&Event>,
            now: i64,
        ) -> Result<(), StoreError> {
            self.change().save(entry, event, now)
        }
        fn save_lines(&mut self, lines: &[(JobId, Line)]) -> Result<(), StoreError> {
            self.change().save_lines(lines)
        }
        fn last_numbers(&self) -> Result<(i64, i64), StoreError> {
            self.0.last_numbers()
        }
        fn save_book(
            &mut self,
            book: &Book,
            event: Option<&Event>,
            now: i64,
        ) -> Result<(), StoreError> {
            self.change().save_book(book, event, now)
        }
        fn alarms(&self) -> Result<Vec<Alarm>, StoreError> {
            self.0.alarms()
        }
        fn save_alarms(
            &mut self,
            alarms: &[Alarm],
            events: &[(Option<JobId>, Event)],
            now: i64,
        ) -> Result<(), StoreError> {
            self.change().save_alarms(alarms, events, now)
        }
        fn unfinished(&self) -> Result<Vec<Entry>, StoreError> {
            self.0.unfinished()
        }
        fn entry(&self, id: JobId) -> Result<Option<Entry>, StoreError> {
            self.0.entry(id)
        }
        fn finished(&self, state: Option<State>, limit: u32) -> Result<Vec<Entry>, StoreError> {
            self.0.finished(state, limit)
        }
        fn totals(&self) -> Result<Vec<(State, u64)>, StoreError> {
            self.0.totals()
        }
        fn ended(&self) -> Result<Vec<(JobId, i64)>, StoreError> {
            self.0.ended()
        }
        fn forget(&mut self, jobs: &[JobId], before: i64) -> Result<(), StoreError> {
            self.change().forget(jobs, before)
        }
        fn crashes(&self) -> Result<Crashes, StoreError> {
            self.0.crashes()
        }
        fn save_crashes(&mut self, crashes: &Crashes) -> Result<(), StoreError> {
            self.change().save_crashes(crashes)
        }
        fn rebuilt(&self) -> Result<Option<Rebuilt>, StoreError> {
            self.0.rebuilt()
        }
    }

    /// A machine with all the memory in the world, on which nothing runs. It
    /// only counts how many supervisors it was told to start.
    #[derive(Clone, Default)]
    struct Calm(std::rc::Rc<Cell<u32>>);

    impl crate::ports::MemoryReader for Calm {
        fn read(&self) -> io::Result<crate::ports::Memory> {
            Ok(crate::ports::Memory {
                total: 64 << 30,
                available: 60 << 30,
                pressure: 1,
                ..Default::default()
            })
        }
    }

    impl crate::ports::Executor for Calm {
        fn is_complete(&self, _: JobId) -> bool {
            true
        }
        fn launch(&mut self, _: JobId, _: u32, _: u64) -> Result<i32, crate::ports::NoLaunch> {
            self.0.set(self.0.get() + 1);
            Ok(1)
        }
        fn shorten_log(&mut self, _: JobId, _: u32, _: u64) -> io::Result<()> {
            Ok(())
        }
        fn withdraw(&mut self, _: JobId) -> io::Result<()> {
            Ok(())
        }
        fn restore(&mut self, _: JobId, _: u32) -> io::Result<()> {
            Ok(())
        }
        fn papers(&self, _: JobId, _: u32) -> io::Result<crate::ports::Papers> {
            use crate::core::reconcile::Paper;
            Ok(crate::ports::Papers {
                start: Paper::Missing,
                refused: None,
                result: Paper::Missing,
            })
        }
        fn write_stop(&mut self, _: JobId, _: u32, _: crate::ports::StopOrder) -> io::Result<()> {
            Ok(())
        }
        fn reap(&mut self) -> Vec<crate::ports::Reaped> {
            Vec::new()
        }
        fn forget_environment(&mut self, _: JobId) {}
        fn free_disk_mb(&self) -> io::Result<u64> {
            Ok(500_000)
        }
    }

    impl crate::ports::Processes for Calm {
        fn follow(&mut self, _: &[(JobId, u32)]) {}
        fn look(
            &mut self,
            _: JobId,
            _: u32,
            _: Option<&crate::ports::Ident>,
        ) -> io::Result<crate::ports::Presence> {
            Ok(Default::default())
        }
        fn remaining(&mut self, _: JobId, _: u32) -> io::Result<crate::ports::Presence> {
            Ok(Default::default())
        }
        fn name(&self, _: &crate::ports::Ident) -> String {
            String::new()
        }
        fn usage(&mut self, _: JobId, _: u32, _: u64) -> crate::ports::Usage {
            Default::default()
        }
        fn signal(&mut self, _: JobId, _: u32, _: &crate::ports::Ident, _: i32) -> io::Result<()> {
            Ok(())
        }
        fn forget(&mut self, _: JobId) {}
    }

    /// How long until a job is handed to a supervisor, if each change of the
    /// ledger takes so many milliseconds. `None`: it was not within 45 seconds.
    fn starts_after(drive_ms: u64) -> (Option<Duration>, String) {
        use crate::core::rules::Rules;
        use crate::mac::clock::SystemClock;
        use crate::sched::{Parts, Scheduler};
        let folder = TempDir::new("drive");
        let store = SqliteStore::open(&Home::new(folder.path().to_owned()), false).unwrap();
        let store = OnSlowDrive(store, Duration::from_millis(drive_ms));
        let calm = Calm::default();
        let parts = Parts {
            exec: calm.clone(),
            procs: calm.clone(),
            store: Patient::new(store, Duration::from_secs(300)).unwrap(),
            clock: SystemClock,
            memory: calm.clone(),
        };
        let rules = Rules::for_machine(65_536, 1_000_000);
        assert_eq!(rules.ledger_wait_ms, 2_000, "it waits longer than that");
        let mut sched = Scheduler::new(parts, "boot", "build", rules).unwrap();
        let new = NewJob {
            request_id: "a".into(),
            command: vec!["work".into()],
            cwd: "/tmp".into(),
            need_mb: 100,
            stop_mb: None,
            remind_secs: None,
            level: crate::core::model::Level::Normal,
            can_stop: true,
            uses_gpu: false,
            shares: Default::default(),
            sent_shares: Default::default(),
            kind: None,
            submitted_by: "tests".into(),
            line: Line::default(),
        };
        sched.submit(new, Box::new(|_, _, _| Ok(()))).unwrap();
        let begun = Instant::now();
        while begun.elapsed() < Duration::from_secs(45) {
            let pace = sched.tick();
            if calm.0.get() > 0 {
                return (Some(begun.elapsed()), String::new());
            }
            let pause = pace.ms().unwrap_or(1_000).min(1_000);
            std::thread::sleep(Duration::from_millis(pause));
        }
        let view = sched
            .view(1)
            .map(|v| (v.entry.job.state, v.entry.job.reason));
        (None, format!("{view:?}, trouble: {:?}", sched.trouble()))
    }

    #[test]
    fn on_a_drive_that_is_always_slow_jobs_still_start() {
        let (quick, why) = starts_after(500);
        assert!(quick.is_some(), "0.5 s for each change: {why}");
        let (slow, why) = starts_after(1_200);
        assert!(
            slow.is_some(),
            "with 0.5 s for each change it takes {quick:?}, with 1.2 s it never starts: {why}"
        );
    }
}
