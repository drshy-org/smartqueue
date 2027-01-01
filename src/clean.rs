//! Deleting what nobody needs any more: old jobs with everything that belongs
//! to them, and much earlier their logs, which take most of the space.
//!
//! This walks through all job folders, so it runs in a thread of its own. It
//! only touches jobs that have ended. If one of them is to run again after
//! all, see [`Wanted`].

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::UNIX_EPOCH;

use crate::core::model::JobId;
use crate::core::rules::Rules;
use crate::mac::disk;
use crate::paths::Home;

/// What to do in one round.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Order {
    /// These have ended so long ago that nothing of them is kept.
    pub expired: Vec<JobId>,
    /// All others that have ended, the first to end first, and when.
    pub ended: Vec<(JobId, i64)>,
    /// Delete all logs of jobs that ended before this time.
    pub logs_before: i64,
    /// All logs together may take so much, also those of running jobs.
    pub log_total_mb: u64,
    /// The disk is nearly full: delete logs of jobs that ended before this
    /// time until so many MB are free.
    pub room: Option<(i64, u64)>,
    /// Nobody goes back any more to the ledger from before the last update.
    pub old_ledger: bool,
}

impl Order {
    /// `ended`: every job that has ended, the first to end first, and when.
    /// `upgraded_at`: when an update has changed the ledger, if one ever has.
    /// `free_mb`: how much room there is on the disk, if that is known.
    pub fn new(
        mut ended: Vec<(JobId, i64)>,
        now: i64,
        upgraded_at: Option<i64>,
        free_mb: Option<u64>,
        r: &Rules,
    ) -> Self {
        let is_low = free_mb.is_some_and(|mb| mb < r.disk_min_mb);
        let room = is_low.then_some((now - HOUR_MS, r.disk_min_mb));
        // The version before may have kept more. Whoever wants that as well has
        // a day to say so.
        if upgraded_at.is_some_and(|at| (0..DAY_MS).contains(&(now - at))) {
            return Order {
                ended,
                logs_before: i64::MIN,
                log_total_mb: ANY_MB,
                room,
                ..Order::default()
            };
        }
        let old = now - i64::from(r.keep_days) * DAY_MS;
        let expired: Vec<JobId> = ended
            .iter()
            .take_while(|(_, at)| *at < old)
            .take(MOST_AT_ONCE)
            .map(|(id, _)| *id)
            .collect();
        ended.drain(..expired.len());
        Order {
            expired,
            ended,
            logs_before: now.saturating_sub_unsigned(r.log_keep_ms),
            log_total_mb: r.log_total_mb,
            room,
            old_ledger: upgraded_at.is_some_and(|at| at < old),
        }
    }
}

/// When an update has changed the ledger, as far as anybody can tell: as long
/// as there is a copy from before.
pub fn upgraded_at(home: &Home) -> Option<i64> {
    let copy = fs::metadata(home.ledger_before_upgrade()).ok()?;
    let age = copy.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(age.as_millis()).ok()
}

/// No limit, but still a number of bytes.
pub const ANY_MB: u64 = u64::MAX >> 20;
pub const HOUR_MS: i64 = 3_600_000;
pub const DAY_MS: i64 = 24 * HOUR_MS;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Done {
    /// Nothing is left of these.
    pub gone: Vec<JobId>,
    pub logs: usize,
    pub freed_mb: u64,
}

/// So many jobs in one round, so that nobody has to wait for long.
pub const MOST_AT_ONCE: usize = 500;

pub const GOING: &str = "going-";

/// Jobs that somebody wants to run again. Nothing of them may be deleted any
/// more, although they had ended when the order was given.
#[derive(Clone, Default)]
pub struct Wanted(Arc<Mutex<HashSet<JobId>>>);

impl Wanted {
    fn jobs(&self) -> MutexGuard<'_, HashSet<JobId>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whatever is being deleted at the moment is finished first.
    pub fn keep(&self, job: JobId) {
        self.jobs().insert(job);
    }

    /// Before the next order is given.
    pub fn clear(&self) {
        self.jobs().clear();
    }

    /// Do this unless somebody wants the job, and let nobody want it meanwhile.
    fn unless<T>(&self, job: JobId, what: impl FnOnce() -> T) -> Option<T> {
        let jobs = self.jobs();
        (!jobs.contains(&job)).then(what)
    }
}

/// Whether the folder of the job says as well that this run has ended and that
/// nothing has happened since.
pub fn was_the_last(home: &Home, job: JobId, n: u32) -> bool {
    let dir = home.job(job);
    let last = fs::read_to_string(dir.current()).unwrap_or_default();
    last.trim().parse() == Ok(n) && dir.result(n).exists()
}

pub fn clean(home: &Home, order: &Order, wanted: &Wanted) -> Done {
    let mut done = Done::default();
    // Left over from a round that was cut off.
    for path in entries(&home.jobs()) {
        let name = path.file_name().unwrap_or_default();
        if name.to_string_lossy().starts_with(GOING) {
            let _ = fs::remove_dir_all(&path);
        }
    }
    for &job in &order.expired {
        if matches!(wanted.unless(job, || remove(home, job)), Some(Ok(()))) {
            done.gone.push(job);
        }
    }
    if order.old_ledger {
        let _ = fs::remove_file(home.ledger_before_upgrade());
    }
    let logs = entries(&home.jobs()).into_iter().map(|p| (logs_of(&p), p));
    let mut logs: HashMap<_, _> = logs.map(|(logs, folder)| (folder, logs)).collect();
    let mut total: u64 = logs.values().flatten().map(|(_, bytes)| bytes).sum();
    let most = order.log_total_mb << 20;
    for &(job, ended_at) in &order.ended {
        let is_needed = || {
            let room = order.room.filter(|(before, _)| ended_at < *before);
            room.is_some_and(|(_, mb)| free_mb(home) < mb)
        };
        if ended_at >= order.logs_before && total <= most && !is_needed() {
            break;
        }
        let Some(logs) = logs.remove(home.job(job).root()) else {
            continue;
        };
        wanted.unless(job, || {
            for (path, bytes) in logs {
                if fs::remove_file(&path).is_ok() {
                    done.logs += 1;
                    done.freed_mb += bytes >> 20;
                    total = total.saturating_sub(bytes);
                }
            }
        });
    }
    done
}

/// Out of the way in one step, so that a crash in the middle does not leave
/// half a job.
fn remove(home: &Home, job: JobId) -> io::Result<()> {
    let going = home.jobs().join(format!("{GOING}{job}"));
    match fs::rename(home.job(job).root(), &going) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
        Ok(()) => fs::remove_dir_all(&going),
    }
}

fn entries(folder: &Path) -> Vec<PathBuf> {
    let list = fs::read_dir(folder).into_iter().flatten().flatten();
    list.map(|e| e.path()).collect()
}

/// The logs in a job folder with the space that each takes. Only what is really
/// ours: a link may lead anywhere.
fn logs_of(folder: &Path) -> Vec<(PathBuf, u64)> {
    let is_real = fs::symlink_metadata(folder).is_ok_and(|m| m.is_dir());
    entries(folder)
        .into_iter()
        .filter(|p| is_real && is_log(p))
        .filter_map(|p| fs::symlink_metadata(&p).ok().map(|m| (p, m)))
        .filter(|(_, m)| m.is_file())
        .map(|(p, m)| (p, disk::taken(&m)))
        .collect()
}

/// As in [`crate::paths::JobDir::log`].
fn is_log(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let n = name
        .strip_prefix("attempt-")
        .and_then(|n| n.strip_suffix(".log"));
    n.is_some_and(|n| n.parse::<u32>().is_ok())
}

fn free_mb(home: &Home) -> u64 {
    disk::space(home.root()).map_or(u64::MAX, |s| s.free_mb)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::{Level, Line, Phase, State};
    use crate::core::shares::Shares;
    use crate::core::state;
    use crate::ports::{Entry, Event, NewJob, Store, Submitted};
    use crate::sqlite::SqliteStore;
    use crate::testing::TempDir;

    fn log(home: &Home, job: JobId, n: u32, mb: usize) {
        fs::create_dir_all(home.job(job).root()).unwrap();
        fs::write(home.job(job).log(n), vec![b'x'; mb << 20]).unwrap();
        fs::write(home.job(job).spec(), "{}").unwrap();
    }

    #[test]
    fn the_oldest_logs_go_first_and_only_until_it_is_enough() {
        let folder = TempDir::new("clean");
        let home = Home::new(folder.path().to_owned());
        for job in 1..=5 {
            log(&home, job, 1, 2);
        }
        log(&home, 2, 2, 2);
        // Job 1 still runs. Job 3 has ended first.
        let order = Order {
            ended: vec![(3, 10), (2, 20), (4, 30), (5, 40)],
            log_total_mb: 7,
            ..Order::default()
        };
        let done = clean(&home, &order, &Wanted::default());
        assert_eq!((done.logs, done.freed_mb), (3, 6));
        let left = |job, n| home.job(job).log(n).exists();
        assert!(left(1, 1) && left(4, 1) && left(5, 1));
        assert!(!left(3, 1) && !left(2, 1) && !left(2, 2));
        assert!(home.job(3).spec().exists(), "only the log is gone");
        assert_eq!(clean(&home, &order, &Wanted::default()), Done::default());
    }

    /// A job that has ended, or is still waiting, with all its files.
    fn job(home: &Home, store: &mut SqliteStore, name: &str, ends: Option<i64>) -> JobId {
        let new = NewJob {
            request_id: name.into(),
            command: vec!["work".into()],
            cwd: "/tmp".into(),
            need_mb: 1,
            stop_mb: None,
            remind_secs: None,
            level: Level::Normal,
            can_stop: true,
            uses_gpu: false,
            shares: Shares::new(),
            sent_shares: Shares::new(),
            kind: Some("work".into()),
            submitted_by: "tests".into(),
            line: Line::default(),
        };
        let Submitted::New(mut job) = store.submit(&new, 1, Box::new(|_| Ok(()))).unwrap() else {
            panic!("{name} twice");
        };
        let (dir, id) = (home.job(job.id), job.id);
        log(home, id, 1, 1);
        for file in [
            dir.env(),
            dir.current(),
            dir.lock(),
            dir.procs(),
            dir.start(1),
            dir.main(1),
            dir.stop(1),
            dir.result(1),
        ] {
            fs::write(file, "x").unwrap();
        }
        if let Some(at) = ends {
            let mut run = state::begin(&mut job, "boot", 0, 1).unwrap();
            run.ended_at = Some(at);
            store
                .save(
                    &Entry {
                        job: job.clone(),
                        attempt: Some(run.clone()),
                    },
                    None,
                    1,
                )
                .unwrap();
            (job.state, run.phase) = (State::Succeeded, Phase::Ended);
            job.updated_at = at;
            let entry = Entry {
                job,
                attempt: Some(run),
            };
            let event = Event {
                kind: "ended",
                text: String::new(),
            };
            store.save(&entry, Some(&event), at).unwrap();
        }
        id
    }

    /// What the daemon does once an hour.
    fn tidy(home: &Home, store: &mut SqliteStore, now: i64, free_mb: u64) -> Done {
        let rules = Rules::for_machine(65_536, 1_000_000);
        let order = Order::new(store.ended().unwrap(), now, None, Some(free_mb), &rules);
        let done = clean(home, &order, &Wanted::default());
        let old = now - i64::from(rules.keep_days) * DAY_MS;
        store.forget(&done.gone, old).unwrap();
        done
    }

    fn files(home: &Home, job: JobId) -> usize {
        entries(home.job(job).root()).len()
    }

    #[test]
    fn logs_go_after_a_day_and_everything_else_after_thirty() {
        let folder = TempDir::new("clean-time");
        let home = Home::new(folder.path().to_owned());
        let mut store = SqliteStore::open(&home, false).unwrap();
        let begin = 1_000 * DAY_MS;
        let first = job(&home, &mut store, "first", Some(begin));
        let later = job(&home, &mut store, "later", Some(begin + 2 * HOUR_MS));
        let waiting = job(&home, &mut store, "waiting", None);
        let plenty = 500_000;
        let rows = |table: &str| {
            let db = rusqlite::Connection::open(home.ledger()).unwrap();
            let count = format!("SELECT count(*) FROM {table}");
            db.query_row(&count, [], |r| r.get::<_, i64>(0)).unwrap()
        };
        let all = files(&home, first);

        let done = tidy(&home, &mut store, begin + 23 * HOUR_MS, plenty);
        assert_eq!(done, Done::default());

        let done = tidy(&home, &mut store, begin + 25 * HOUR_MS, plenty);
        assert_eq!((done.logs, done.gone), (1, vec![]));
        assert!(!home.job(first).log(1).exists() && home.job(later).log(1).exists());
        assert_eq!(files(&home, first), all - 1, "only the log is gone");
        assert!(store.entry(first).unwrap().unwrap().attempt.is_some());

        let done = tidy(&home, &mut store, begin + 29 * DAY_MS, plenty);
        assert_eq!((done.logs, done.gone), (1, vec![]));
        assert_eq!((rows("jobs"), rows("attempts")), (3, 2));

        let done = tidy(&home, &mut store, begin + 31 * DAY_MS, plenty);
        assert_eq!(done.gone, [first, later]);
        assert_eq!((rows("jobs"), rows("attempts")), (1, 0));
        // Only that the last one has been submitted.
        assert_eq!(rows("events"), 1);
        // Whoever has not ended keeps everything, however old it is.
        assert_eq!(entries(&home.jobs()), [home.job(waiting).root().to_owned()]);
        assert_eq!(files(&home, waiting), all);
        let done = tidy(&home, &mut store, begin + 900 * DAY_MS, 0);
        assert_eq!(done, Done::default());
        assert!(store.entry(waiting).unwrap().is_some());
    }

    #[test]
    fn nothing_old_is_deleted_on_the_day_after_an_update() {
        let folder = TempDir::new("clean-update");
        let home = Home::new(folder.path().to_owned());
        let mut store = SqliteStore::open(&home, false).unwrap();
        assert_eq!(upgraded_at(&home), None);
        fs::write(home.ledger_before_upgrade(), "x").unwrap();
        let begin = upgraded_at(&home).unwrap();
        let now = crate::ports::Clock::wall_ms(&crate::mac::clock::SystemClock);
        assert!((0..60_000).contains(&(now - begin)));
        let older = job(&home, &mut store, "older", Some(begin - 40 * DAY_MS));
        let old = job(&home, &mut store, "old", Some(begin - 2 * DAY_MS));
        let rules = Rules {
            // Far less than there is.
            log_total_mb: 0,
            ..Rules::for_machine(65_536, 1_000_000)
        };
        let tidy = |store: &SqliteStore, now: i64, free_mb: u64| {
            let ended = store.ended().unwrap();
            let order = Order::new(ended, now, upgraded_at(&home), Some(free_mb), &rules);
            clean(&home, &order, &Wanted::default())
        };
        assert_eq!(tidy(&store, begin + 23 * HOUR_MS, 500_000), Done::default());
        // From then on the settings count.
        let done = tidy(&store, begin + 25 * HOUR_MS, 500_000);
        assert_eq!((done.gone, done.logs), (vec![older], 1));
        assert!(home.job(old).root().exists() && !home.job(old).log(1).exists());
        // The older ledger is kept as long as everything else.
        assert!(home.ledger_before_upgrade().exists());
        tidy(&store, begin + 31 * DAY_MS, 500_000);
        assert!(!home.ledger_before_upgrade().exists() && home.ledger().exists());
        // A nearly full disk cannot wait for a day.
        let order = Order::new(vec![], begin, Some(begin), Some(5), &rules);
        assert_eq!(order.room, Some((begin - HOUR_MS, rules.disk_min_mb)));
    }

    #[test]
    fn only_the_folder_knows_whether_anything_has_run_since() {
        let folder = TempDir::new("clean-since");
        let home = Home::new(folder.path().to_owned());
        log(&home, 1, 1, 1);
        let dir = home.job(1);
        fs::write(dir.result(1), "x").unwrap();
        fs::write(dir.current(), "1\n").unwrap();
        assert!(was_the_last(&home, 1, 1));
        // It is to run once more, or has done so.
        for (current, ended) in [(crate::mac::exec::AGAIN, 1), ("2", 1), ("2", 2)] {
            fs::write(dir.current(), current).unwrap();
            fs::write(dir.result(ended), "x").unwrap();
            assert!(!was_the_last(&home, 1, 1), "{current}");
        }
        assert!(!was_the_last(&home, 2, 0), "it has never run");
    }

    #[test]
    fn a_nearly_full_disk_leaves_only_the_logs_of_the_last_hour() {
        let folder = TempDir::new("clean-hour");
        let home = Home::new(folder.path().to_owned());
        let mut store = SqliteStore::open(&home, false).unwrap();
        let now = 1_000 * DAY_MS;
        let old = job(&home, &mut store, "old", Some(now - 61 * 60_000));
        let young = job(&home, &mut store, "young", Some(now - 59 * 60_000));
        assert_eq!(tidy(&home, &mut store, now, 500_000).logs, 0);
        // The disk of this machine is not nearly full, so pretend a little more.
        let rules = Rules {
            disk_min_mb: u64::MAX,
            ..Rules::for_machine(65_536, 1_000_000)
        };
        let order = Order::new(store.ended().unwrap(), now, None, Some(5), &rules);
        assert_eq!(clean(&home, &order, &Wanted::default()).logs, 1);
        assert!(!home.job(old).log(1).exists() && home.job(young).log(1).exists());
    }

    #[test]
    fn a_full_disk_costs_the_logs_of_yesterday() {
        let folder = TempDir::new("clean-full");
        let home = Home::new(folder.path().to_owned());
        (1..=3).for_each(|job| log(&home, job, 1, 1));
        let mut order = Order {
            ended: vec![(1, 10), (2, 20), (3, 30)],
            log_total_mb: 100,
            room: Some((25, 0)),
            ..Order::default()
        };
        assert_eq!(
            clean(&home, &order, &Wanted::default()).logs,
            0,
            "there is room"
        );
        order.room = Some((25, u64::MAX));
        assert_eq!(clean(&home, &order, &Wanted::default()).logs, 2);
        assert!(home.job(3).log(1).exists(), "too young");
    }

    #[test]
    fn nothing_of_an_old_job_is_left() {
        let folder = TempDir::new("clean-old");
        let home = Home::new(folder.path().to_owned());
        (1..=2).for_each(|job| log(&home, job, 1, 1));
        // A round that was cut off.
        fs::create_dir(home.jobs().join("going-7")).unwrap();
        let order = Order {
            expired: vec![1, 9],
            ended: vec![(2, 5)],
            log_total_mb: 100,
            ..Order::default()
        };
        let done = clean(&home, &order, &Wanted::default());
        assert_eq!(done.gone, [1, 9], "9 had no folder any more");
        let left = entries(&home.jobs());
        assert_eq!(left, [home.job(2).root().to_owned()]);
    }

    #[test]
    fn nothing_outside_of_the_folder_is_deleted() {
        let folder = TempDir::new("clean-link");
        let home = Home::new(folder.path().join("home"));
        let other = folder.path().join("other");
        fs::create_dir_all(home.jobs()).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("diary.log"), "not ours").unwrap();
        // The folder of job 1 has been replaced by a link.
        std::os::unix::fs::symlink(&other, home.job(1).root()).unwrap();
        let order = Order {
            ended: vec![(1, 10)],
            log_total_mb: 0,
            ..Order::default()
        };
        let done = clean(&home, &order, &Wanted::default());
        assert!(other.join("diary.log").exists(), "deleted: {done:?}");
    }

    #[test]
    fn whoever_is_to_run_again_keeps_everything() {
        let folder = TempDir::new("clean-wanted");
        let home = Home::new(folder.path().to_owned());
        (1..=4).for_each(|job| log(&home, job, 1, 1));
        let order = Order {
            expired: vec![1, 2],
            ended: vec![(3, 10), (4, 20)],
            log_total_mb: 0,
            ..Order::default()
        };
        let wanted = Wanted::default();
        wanted.keep(1);
        wanted.keep(3);
        let done = clean(&home, &order, &wanted);
        assert_eq!((done.gone, done.logs), (vec![2], 1));
        assert!(home.job(1).log(1).exists() && home.job(3).log(1).exists());
        wanted.clear();
        assert_eq!(clean(&home, &order, &wanted).gone, [1, 2]);
    }
}
