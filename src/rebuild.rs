//! A new ledger from what is in the job folders, if the old one is damaged or
//! gone.
//!
//! Only what is certain is taken over: a result that was stored, and a run
//! that is still alive. Of everything else nobody can say whether it was
//! waiting, or cancelled long ago. So it ends as `interrupted` and is not run
//! again by itself.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::core::gpu::Book;
use crate::core::model::{Attempt, Ending, Job, JobId, Level, Line, Phase, State, Stop, StopWhy};
use crate::core::reconcile::Paper;
use crate::core::rules::Rules;
use crate::core::shares::{self, Shares};
use crate::files::{ResultFile, Spec, StopFile};
use crate::folder;
use crate::mac::clock::SystemClock;
use crate::mac::exec::{AGAIN, NO_RUN};
use crate::mac::proc::{MacProcesses, Rosters};
use crate::mac::sys::random_id;
use crate::mac::{disk, lock};
use crate::paths::Home;
use crate::ports::{Clock, Entry, Ident, Processes, Rebuilt, StartPaper, StoreError};
use crate::spare::Spare;
use crate::sqlite::SqliteStore;

/// What a job folder tells about its last run.
pub struct Found {
    pub job: JobId,
    pub spec: Option<Spec>,
    /// The highest number that any of its files carries, or 0.
    pub last: u32,
    pub start: Option<StartPaper>,
    pub result: Option<ResultFile>,
    /// It had been asked to stop, on these terms. Why was only in the ledger.
    pub stop: Option<StopFile>,
    /// Somebody wanted it to run once more. That run had not begun.
    pub again: bool,
    /// Something in its folder cannot be read at all.
    pub unreadable: bool,
}

impl Found {
    /// Of a run that has been started since the machine was: whoever may still
    /// be there has to be looked for.
    pub fn supervisor(&self, boot_id: &str) -> Option<&Ident> {
        let start = self.start.as_ref().filter(|s| s.boot_id == boot_id);
        start.map(|s| &s.supervisor)
    }

    /// `current` may have been changed by us meanwhile.
    fn look_again(&mut self, home: &Home) {
        let now = look_at(home, self.job, self.last);
        *self = Found {
            again: self.again,
            unreadable: self.unreadable || now.unreadable,
            ..now
        };
    }
}

/// Of the machine, as it is now.
pub struct Present<'a> {
    pub boot_id: &'a str,
    pub os_build: &'a str,
    pub rules: &'a Rules,
}

/// Put a new ledger in the place of one that is of no use. If this is cut off,
/// the next start begins again: until everything is in, the new one counts as
/// lost.
pub fn rebuild(home: &Home, why: &StoreError, now: &Present) -> Result<SqliteStore, StoreError> {
    let wall = SystemClock.wall_ms();
    let kept = with_spare(home, || {
        SqliteStore::set_aside(home, why, wall).map_err(cannot_save)
    })?;
    with_spare(home, || fill(home, why, now, wall, kept.as_ref()))
}

fn cannot_save(error: io::Error) -> StoreError {
    StoreError::CannotSave(error.to_string())
}

/// If the disk is full, once more with the room that was set aside for this.
fn with_spare<T>(
    home: &Home,
    mut what: impl FnMut() -> Result<T, StoreError>,
) -> Result<T, StoreError> {
    match what() {
        Err(StoreError::CannotSave(_)) if Spare::new(home).give_up() => what(),
        done => done,
    }
}

fn fill(
    home: &Home,
    why: &StoreError,
    now: &Present,
    wall: i64,
    kept: Option<&PathBuf>,
) -> Result<SqliteStore, StoreError> {
    let mut found = look(home).map_err(cannot_save)?;
    for one in &mut found {
        one.unreadable |= failed(withdraw(home, one))?;
    }
    let ledger_id = ledger_id(&found).unwrap_or_else(random_id);
    let rosters = Arc::new(Rosters::new(None));
    let mut procs = MacProcesses::new(home.clone(), &ledger_id, now.boot_id, rosters);
    let deadline = Instant::now() + Duration::from_millis(now.rules.start_timeout_ms);
    let mut entries = Vec::new();
    let mut names = HashSet::new();
    let (mut running, mut interrupted) = (0_u32, 0_u32);
    for one in &mut found {
        let alive = settle(home, one, &mut procs, now.boot_id, deadline).unwrap_or_else(|_| {
            // Then nobody can say that it is gone.
            one.unreadable = true;
            one.last > 0
        });
        if alive {
            one.unreadable |= failed(restore(home, one))?;
        }
        let mut entry = entry(one, alive, now.boot_id, SystemClock.elapsed_ms(), wall);
        // What it is and how much memory it takes comes out soon, or that it
        // has ended meanwhile.
        entry.job.left_behind = !alive && procs.somebody_is_left(one.job, one.last);
        if entry.job.state == State::Succeeded {
            // It may hold secrets, and nobody will look at this job again.
            let _ = fs::remove_file(home.job(one.job).env());
        }
        if !names.insert(entry.job.request_id.clone()) {
            entry.job.request_id = format!("{} (job {})", entry.job.request_id, one.job);
        }
        running += u32::from(alive);
        interrupted += u32::from(entry.job.state == State::Interrupted);
        entries.push(entry);
    }
    let odd: Vec<String> = found
        .iter()
        .filter(|f| f.unreadable)
        .map(|f| f.job.to_string())
        .collect();
    // Nobody knows any more what the GPU jobs have done to this machine.
    let mut book = Book::default();
    book.on_start(1, now.os_build, wall / 1_000, now.rules);
    let rebuilt = Rebuilt {
        at: wall,
        text: format!(
            "{why}; it was put together again from what is in the job folders: jobs {}, still running {running}, marked as interrupted because nobody can say whether they were still to run {interrupted}{}{}",
            entries.len(),
            if odd.is_empty() {
                String::new()
            } else {
                format!("; not all files can be read of jobs {}", odd.join(", "))
            },
            kept.map_or(String::new(), |path| format!(
                "; what is left of the old one is {}",
                path.display()
            ))
        ),
    };
    SqliteStore::rebuild(home, ledger_id, &entries, &book, &rebuilt)
}

/// One job that nobody can do anything about must not keep out all others. But
/// if the disk is full, there is still something to be done.
fn failed(done: io::Result<()>) -> Result<bool, StoreError> {
    match done {
        Err(error) if disk::is_full(&error) => Err(cannot_save(error)),
        done => Ok(done.is_err()),
    }
}

/// Find out whether anything of the last run is still there. A supervisor that
/// has just been started gets the time to say what it has done.
fn settle(
    home: &Home,
    found: &mut Found,
    procs: &mut MacProcesses,
    boot_id: &str,
    deadline: Instant,
) -> io::Result<bool> {
    loop {
        // Most have ended long ago. If their result is there, or no trace of
        // this boot, only the lock can tell that somebody still is.
        let started = found.supervisor(boot_id).cloned();
        let over = started.is_none() || found.result.is_some();
        if over && !lock::is_held(&home.job(found.job).lock())? {
            let before = found.start.clone();
            found.look_again(home);
            if found.start == before || found.result.is_some() {
                return Ok(false);
            }
            continue;
        }
        // Processes first, files second. See `core::reconcile`.
        let there = procs.look(found.job, found.last, started.as_ref())?;
        found.look_again(home);
        if there.is_empty() {
            return Ok(false);
        }
        if found.start.is_some() || Instant::now() >= deadline {
            return Ok(true);
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Which ledger these jobs belonged to. Their processes carry its name.
pub fn ledger_id(found: &[Found]) -> Option<String> {
    let mut specs = found.iter().rev().filter_map(|f| f.spec.as_ref());
    specs.next().map(|s| s.ledger_id.clone())
}

/// Look through all job folders, in the order in which they were submitted.
/// Output that somebody has kept from an earlier installation is no job.
pub fn look(home: &Home) -> io::Result<Vec<Found>> {
    let mut jobs = folder::jobs(home)?;
    jobs.retain(|&job| {
        let traces = folder::traces(home, job);
        traces.is_known || traces.is_empty
    });
    Ok(jobs.into_iter().map(|job| look_at(home, job, 0)).collect())
}

/// There has been a run `last`, even if none of its files says so any more.
fn look_at(home: &Home, job: JobId, mut last: u32) -> Found {
    let dir = home.job(job);
    let mut reader = Reader::default();
    let names = reader.read(|| {
        let items = fs::read_dir(dir.root())?;
        items.map(|i| Ok(i?.file_name())).collect::<io::Result<_>>()
    });
    for name in names.unwrap_or_else(Vec::new) {
        last = last.max(name.to_str().map_or(0, folder::run_of));
    }
    let current = fs::read_to_string(dir.current()).unwrap_or_default();
    last = last.max(current.trim().parse().unwrap_or(0));
    let paper = |paper| match paper {
        Paper::Read(value) => Some(value),
        Paper::Missing | Paper::Unreadable => None,
    };
    let spec: Option<Spec> = reader.read(|| disk::read_json(&dir.spec())).and_then(paper);
    Found {
        job,
        // A folder that somebody has copied is not another job.
        spec: spec.filter(|s| s.job == job),
        last,
        start: match reader.read(|| disk::read_sealed_json(&dir.start(last))) {
            Some(Paper::Read(start)) => Some(start),
            _ => None,
        },
        result: match reader.read(|| disk::read_json(&dir.result(last))) {
            Some(Paper::Read(result)) => Some(result),
            _ => None,
        },
        stop: match reader.read(|| disk::read_json(&dir.stop(last))) {
            Some(Paper::Read(stop)) => Some(stop),
            Some(Paper::Missing) => None,
            // Nobody is killed on terms that cannot be read.
            Some(Paper::Unreadable) | None => Some(StopFile {
                grace_secs: 10,
                force: false,
            }),
        },
        again: current.trim() == AGAIN,
        unreadable: reader.failed,
    }
}

/// Reads one file after the other, whatever happens to one of them.
#[derive(Default)]
struct Reader {
    failed: bool,
}

impl Reader {
    /// Not at the first try, that may have been bad luck.
    fn read<T>(&mut self, what: impl Fn() -> io::Result<T>) -> Option<T> {
        for pause_ms in [20, 200, 0] {
            match what() {
                Ok(value) => return Some(value),
                Err(error) if error.kind() == io::ErrorKind::PermissionDenied => break,
                Err(_) => thread::sleep(Duration::from_millis(pause_ms)),
            }
        }
        self.failed = true;
        None
    }
}

/// Nothing that was only about to start may do so now.
pub fn withdraw(home: &Home, found: &Found) -> io::Result<()> {
    if found.again {
        // That stops everybody just as well, and has to be known if this is
        // cut off and begins again.
        return Ok(());
    }
    disk::replace(
        &home.job(found.job).current(),
        format!("{NO_RUN}\n").as_bytes(),
    )
}

/// The same for a run that turned out to be alive.
pub fn restore(home: &Home, found: &Found) -> io::Result<()> {
    disk::replace(
        &home.job(found.job).current(),
        format!("{}\n", found.last).as_bytes(),
    )
}

const UNKNOWN: &str =
    "the ledger was lost, and nobody can say whether it was still to run; use retry if you want to";

const WANTED_AGAIN: &str = "somebody wanted it to run once more, and before it could, the ledger was lost; use retry if you still want to";

/// What to write into the new ledger. `alive`: something of the last run is
/// still there.
pub fn entry(found: &Found, alive: bool, boot_id: &str, now_ms: u64, now: i64) -> Entry {
    let id = found.job;
    let (state, reason) = match &found.result {
        _ if alive && found.stop.is_some() => (State::Stopping, "stopping".to_owned()),
        _ if alive => (State::Running, "running".to_owned()),
        _ if found.again => (State::Interrupted, WANTED_AGAIN.to_owned()),
        Some(result) => how_it_ended(&result.ending),
        None if found.spec.is_none() && found.unreadable => (
            State::Interrupted,
            "the ledger was lost, and the files of this job cannot be read, so it may still be running; make sure that it is not before you send the same command a second time".to_owned(),
        ),
        None if found.spec.is_none() => (
            State::Interrupted,
            "the ledger was lost, and so are the files of this job; submit it again".to_owned(),
        ),
        None => (State::Interrupted, UNKNOWN.to_owned()),
    };
    let submitted_at = found.spec.as_ref().map_or(now, |s| s.submitted_at);
    let ended_at = found.result.as_ref().map(|r| r.ended_at);
    let spec = found.spec.clone().unwrap_or_else(|| Spec {
        ledger_id: String::new(),
        job: id,
        request_id: format!("lost-{id}"),
        command: vec!["(unknown)".into()],
        cwd: "/".into(),
        need_mb: 1,
        stop_mb: None,
        remind_secs: None,
        level: Level::Normal,
        // Whatever it is, it is not stopped, and no GPU job starts next to it.
        can_stop: false,
        uses_gpu: alive,
        shares: alive.then(|| Shares::from([(shares::GPU.to_owned(), shares::MOST)])),
        kind: None,
        submitted_by: "(unknown)".into(),
        submitted_at,
    });
    let attempt = (found.last > 0).then(|| {
        let (exit_code, signal) = match found.result.as_ref().map(|r| &r.ending) {
            _ if alive => (None, None),
            Some(Ending::Exited { code, .. }) => (Some(*code), None),
            Some(Ending::Signalled { signal, .. }) => (None, Some(*signal)),
            _ => (None, None),
        };
        let start = found.start.as_ref();
        Attempt {
            n: found.last,
            phase: if alive { Phase::Running } else { Phase::Ended },
            boot_id: start.map_or_else(|| boot_id.to_owned(), |s| s.boot_id.clone()),
            supervisor_pid: start.map(|s| s.supervisor.pid),
            created_at: start.map_or(submitted_at, |s| s.started_at),
            started_at: start.map(|s| s.started_at),
            ended_at: if alive { None } else { ended_at.or(Some(now)) },
            exit_code,
            signal,
            // It was to end, whatever the reason was. So it is not run again.
            stop: found.stop.filter(|_| alive).map(|terms| Stop {
                why: StopWhy::Forgotten,
                who: "the scheduler, before the ledger was lost".into(),
                force: terms.force,
                grace_secs: terms.grace_secs,
                numbers: String::new(),
                asked_at: now,
                done_at: None,
            }),
            asked_mb: spec.need_mb,
            held_mb: spec.need_mb,
            peak_mb: 0,
            partly_seen: true,
            began_ms: start.map_or(now_ms, |s| {
                let ago_ms = u64::try_from(now - s.started_at).unwrap_or(0);
                now_ms.saturating_sub(ago_ms)
            }),
        }
    });
    let shares = spec.shares.unwrap_or_else(|| {
        // From before there were shares.
        shares::complete(&Shares::new(), spec.uses_gpu, shares::GPU_DEFAULT)
    });
    let job = Job {
        id,
        request_id: spec.request_id,
        command: spec.command,
        cwd: spec.cwd,
        need_mb: spec.need_mb,
        ask_mb: spec.need_mb,
        stop_mb: spec.stop_mb,
        sent_need_mb: spec.need_mb,
        sent_stop_mb: spec.stop_mb,
        remind_secs: spec.remind_secs,
        level: spec.level,
        level_set: None,
        can_stop: spec.can_stop,
        uses_gpu: spec.uses_gpu,
        sent_shares: shares.clone(),
        kind: spec.kind,
        shares,
        state,
        reason,
        submitted_by: spec.submitted_by,
        memory_stops: 0,
        interruptions: 0,
        start_failures: 0,
        last_attempt: found.last,
        left_behind: false,
        let_go: false,
        submitted_at,
        queued_at: submitted_at,
        // Whoever was to run again has only been given up now.
        updated_at: ended_at.filter(|_| !alive && !found.again).unwrap_or(now),
        line: Line {
            number: id,
            since_ms: now_ms,
            ..Line::default()
        },
    };
    Entry { job, attempt }
}

fn how_it_ended(ending: &Ending) -> (State, String) {
    match ending {
        Ending::Exited {
            code: 0,
            after_stop: false,
        } => (State::Succeeded, "finished".into()),
        Ending::Exited {
            code,
            after_stop: false,
        } => (State::Failed, format!("exit code {code}")),
        Ending::Signalled {
            signal,
            after_stop: false,
        } => (State::Failed, format!("killed by signal {signal}")),
        Ending::NotStarted { why } => (
            State::Failed,
            format!("the command could not be started: {why}"),
        ),
        Ending::NoRoom { .. } => (State::Interrupted, UNKNOWN.into()),
        Ending::StoppedBeforeStart | Ending::Exited { .. } | Ending::Signalled { .. } => (
            State::Interrupted,
            "it was stopped, and the ledger that said why was lost; use retry if you want to"
                .into(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::sys;
    use crate::ports::Store;
    use crate::testing::TempDir;

    fn spec(job: JobId, request_id: &str) -> Spec {
        Spec {
            ledger_id: "the old one".into(),
            job,
            request_id: request_id.into(),
            command: vec!["work".into(), "hard".into()],
            cwd: "/tmp".into(),
            need_mb: 700,
            stop_mb: Some(900),
            remind_secs: None,
            level: Level::High,
            can_stop: true,
            uses_gpu: false,
            shares: Some(Shares::new()),
            kind: Some("work".into()),
            submitted_by: "tests".into(),
            submitted_at: 5,
        }
    }

    /// A job folder with these files of run `n`.
    fn job(home: &Home, id: JobId, n: u32, start: Option<&StartPaper>, end: Option<Ending>) {
        let dir = home.job(id);
        fs::create_dir_all(dir.root()).unwrap();
        let spec = spec(id, &format!("r{id}"));
        disk::write_plain(&dir.spec(), &disk::to_json(&spec).unwrap()).unwrap();
        if n > 0 {
            disk::replace(&dir.current(), format!("{n}\n").as_bytes()).unwrap();
        }
        if let Some(start) = start {
            disk::write_plain(&dir.start(n), &disk::to_sealed_json(start).unwrap()).unwrap();
        }
        if let Some(ending) = end {
            let result = ResultFile {
                ending,
                ended_at: 77,
            };
            disk::write_plain(&dir.result(n), &disk::to_json(&result).unwrap()).unwrap();
        }
    }

    fn exited(code: i32, after_stop: bool) -> Option<Ending> {
        Some(Ending::Exited { code, after_stop })
    }

    #[test]
    fn only_what_is_certain_is_taken_over() {
        let folder = TempDir::new("rebuild");
        let home = Home::new(folder.path().to_owned());
        let boot_id = sys::boot_id().unwrap();
        let start = |boot: &str| StartPaper {
            supervisor: Ident {
                pid: 1,
                unique: u64::MAX,
            },
            coalition: None,
            boot_id: boot.into(),
            started_at: 50,
        };
        let here = start(&boot_id);
        job(&home, 1, 0, None, None);
        job(&home, 2, 1, Some(&here), exited(0, false));
        job(&home, 3, 2, Some(&here), exited(3, false));
        job(&home, 4, 1, Some(&here), exited(0, true));
        job(&home, 5, 1, Some(&start("before")), None);
        job(&home, 6, 1, Some(&here), None);
        // Somebody holds the lock of number 7, as its command would.
        job(&home, 7, 4, Some(&here), None);
        let held = lock::open(&home.job(7).lock()).unwrap();
        assert!(lock::try_lock(&held).unwrap());
        job(&home, 8, 1, None, None);
        fs::write(home.job(8).spec(), "nonsense").unwrap();
        // The same request twice, and something that is no job at all.
        job(&home, 12, 0, None, None);
        let twin = disk::to_json(&spec(12, "r1")).unwrap();
        fs::write(home.job(12).spec(), twin).unwrap();
        fs::create_dir(home.jobs().join("going-3")).unwrap();
        fs::write(home.ledger(), "nonsense").unwrap();

        let rules = Rules::for_machine(65_536, 1_000_000);
        let present = Present {
            boot_id: &boot_id,
            os_build: "A",
            rules: &rules,
        };
        let why = SqliteStore::open(&home, true).map(|_| ()).unwrap_err();
        let mut store = rebuild(&home, &why, &present).unwrap();
        drop(held);

        assert_eq!(store.ledger_id(), "the old one");
        let state = |id| {
            let entry = store.entry(id).unwrap().unwrap();
            let code = entry.attempt.as_ref().and_then(|a| a.exit_code);
            (entry.job.state, entry.job.last_attempt, code)
        };
        let lost = |n| (State::Interrupted, n, None);
        assert_eq!(state(1), lost(0));
        assert_eq!(state(2), (State::Succeeded, 1, Some(0)));
        assert_eq!(state(3), (State::Failed, 2, Some(3)));
        assert_eq!(state(4).0, State::Interrupted, "stopped, nobody knows why");
        assert_eq!(state(5), lost(1));
        assert_eq!(state(6), lost(1));
        assert_eq!(state(7), (State::Running, 4, None));
        assert_eq!(state(8), lost(1));
        assert_eq!(state(12), lost(0));
        let one = store.entry(3).unwrap().unwrap().job;
        assert_eq!((one.need_mb, one.stop_mb), (700, Some(900)));
        assert_eq!((one.request_id.as_str(), one.level), ("r3", Level::High));
        assert_eq!((one.submitted_at, one.updated_at), (5, 77));

        let current = |id| fs::read_to_string(home.job(id).current()).unwrap();
        assert_eq!(current(7), "4\n", "it is the current run again");
        assert_eq!([1, 6, 8].map(current), ["0\n", "0\n", "0\n"]);

        let rebuilt = store.rebuilt().unwrap().unwrap();
        assert!(rebuilt.text.contains("jobs 9"), "{}", rebuilt.text);
        assert!(rebuilt.text.contains("ledger.broken-"), "{}", rebuilt.text);
        // As after a crash of the machine with GPU jobs.
        let (previous, book) = store.open_boot(&boot_id, 0, 0, &mut |_, _| {}).unwrap();
        assert_eq!(previous.gpu_jobs, 0);
        let allowed = book.allowed(rebuilt.at / 1_000 + 60, &rules);
        assert!(matches!(
            allowed,
            crate::core::gpu::Allowed::OneForNow { .. }
        ));
        drop(store);
        SqliteStore::open(&home, true).unwrap();
    }

    #[test]
    fn a_job_from_before_there_were_shares_gets_the_usual_one() {
        let mut old = serde_json::to_value(spec(1, "a")).unwrap();
        assert!(old.as_object_mut().unwrap().remove("shares").is_some());
        for (uses_gpu, shares) in [
            (true, Shares::from([("gpu".into(), 50)])),
            (false, Shares::new()),
        ] {
            old["uses_gpu"] = uses_gpu.into();
            let spec: Spec = serde_json::from_value(old.clone()).unwrap();
            let found = Found {
                job: 1,
                spec: Some(spec),
                last: 0,
                start: None,
                result: None,
                stop: None,
                again: false,
                unreadable: false,
            };
            let job = entry(&found, false, "boot", 0, 0).job;
            assert_eq!((job.shares, job.sent_shares), (shares.clone(), shares));
        }
    }

    #[test]
    fn whoever_was_to_run_again_has_only_been_given_up_now() {
        let mut found = Found {
            job: 1,
            spec: Some(spec(1, "a")),
            last: 1,
            start: None,
            result: Some(ResultFile {
                ending: Ending::Exited {
                    code: 1,
                    after_stop: false,
                },
                ended_at: 77,
            }),
            stop: None,
            again: false,
            unreadable: false,
        };
        let ended = |found: &Found| entry(found, false, "boot", 0, 5_000).job.updated_at;
        assert_eq!(ended(&found), 77);
        // Or its log would be too old to be kept.
        found.again = true;
        assert_eq!(ended(&found), 5_000);
    }

    #[test]
    fn the_number_of_a_deleted_job_is_not_used_again() {
        let folder = TempDir::new("rebuild-numbers");
        let home = Home::new(folder.path().to_owned());
        let new = |name: &str| crate::ports::NewJob {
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
        let submit = |store: &mut SqliteStore, name: &str| {
            let files = home.clone();
            let name = name.to_owned();
            let request = new(&name);
            let write = Box::new(move |id| {
                let dir = files.job(id);
                fs::create_dir_all(dir.root())?;
                disk::write_plain(&dir.spec(), &disk::to_json(&spec(id, &name))?)
            });
            match store.submit(&request, 1, write).unwrap() {
                crate::ports::Submitted::New(job) => job,
                crate::ports::Submitted::Known(_) => panic!("known already"),
            }
        };
        let mut store = SqliteStore::open(&home, false).unwrap();
        // Job 1 goes on for weeks. Jobs 2 to 5 have ended, and are too old now.
        submit(&mut store, "long");
        let old: Vec<JobId> = (2..=5)
            .map(|n| {
                let mut job = submit(&mut store, &format!("old {n}"));
                (job.state, job.updated_at) = (State::Succeeded, 2);
                let entry = Entry { job, attempt: None };
                store.save(&entry, None, 2).unwrap();
                entry.job.id
            })
            .collect();
        let order = crate::clean::Order {
            expired: old.clone(),
            log_total_mb: 100,
            ..Default::default()
        };
        let done = crate::clean::clean(&home, &order, &Default::default());
        assert_eq!(done.gone, old);
        store.forget(&done.gone, 0).unwrap();
        drop(store);

        fs::remove_file(home.ledger()).unwrap();
        let rules = Rules::for_machine(65_536, 1_000_000);
        let present = Present {
            boot_id: "now",
            os_build: "A",
            rules: &rules,
        };
        let why = SqliteStore::open(&home, true).map(|_| ()).unwrap_err();
        let mut store = rebuild(&home, &why, &present).unwrap();
        let next = submit(&mut store, "next").id;
        assert!(!old.contains(&next), "job {next} was somebody else before");
    }

    #[test]
    fn being_cut_off_is_no_harm() {
        let folder = TempDir::new("rebuild-cut");
        let home = Home::new(folder.path().to_owned());
        job(&home, 1, 0, None, None);
        // The new ledger is there, but nothing is in it.
        drop(SqliteStore::open(&home, false).unwrap());
        let db = rusqlite::Connection::open(home.ledger()).unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys = OFF;
             DROP TABLE events; DROP TABLE stops; DROP TABLE attempts; DROP TABLE jobs; DROP TABLE meta;",
        )
        .unwrap();
        drop(db);
        let rules = Rules::for_machine(65_536, 1_000_000);
        let present = Present {
            boot_id: "now",
            os_build: "A",
            rules: &rules,
        };
        let why = SqliteStore::open(&home, true).map(|_| ()).unwrap_err();
        assert!(matches!(why, StoreError::Lost));
        let store = rebuild(&home, &why, &present).unwrap();
        assert_eq!(
            store.entry(1).unwrap().unwrap().job.state,
            State::Interrupted
        );
        let left: Vec<_> = fs::read_dir(home.root())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|n| n.contains("broken"))
            .collect();
        assert!(left.is_empty(), "there was nothing to keep: {left:?}");
    }

    fn put_together(home: &Home) -> Result<SqliteStore, StoreError> {
        let boot_id = sys::boot_id().unwrap();
        let rules = Rules::for_machine(65_536, 1_000_000);
        let present = Present {
            boot_id: &boot_id,
            os_build: "A",
            rules: &rules,
        };
        let why = SqliteStore::open(home, true).map(|_| ()).unwrap_err();
        rebuild(home, &why, &present)
    }

    fn started_here() -> StartPaper {
        StartPaper {
            supervisor: Ident {
                pid: 1,
                unique: u64::MAX,
            },
            coalition: None,
            boot_id: sys::boot_id().unwrap(),
            started_at: 50,
        }
    }

    #[test]
    fn one_odd_folder_does_not_keep_all_others_out() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: std::path::PathBuf, mode| {
            fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
        };
        let mut failed = Vec::new();
        for odd in [
            "nothing",
            "a file with a number as its name",
            "a folder named 007",
            "a folder named +7",
            "a folder that cannot be read",
            "a spec that cannot be read",
            "a start paper that cannot be read",
        ] {
            let folder = TempDir::new("rebuild-odd");
            let home = Home::new(folder.path().to_owned());
            job(&home, 1, 1, Some(&started_here()), exited(0, false));
            job(&home, 2, 1, Some(&started_here()), exited(3, false));
            match odd {
                "a file with a number as its name" => fs::write(home.jobs().join("9"), "").unwrap(),
                "a folder named 007" => fs::create_dir(home.jobs().join("007")).unwrap(),
                "a folder named +7" => fs::create_dir(home.jobs().join("+7")).unwrap(),
                "a folder that cannot be read" => mode(home.job(2).root().to_owned(), 0o000),
                "a spec that cannot be read" => mode(home.job(2).spec(), 0o000),
                "a start paper that cannot be read" => mode(home.job(2).start(1), 0o000),
                _ => {}
            }
            let made = put_together(&home);
            // Not even the next start helps.
            let again = if made.is_err() {
                put_together(&home).map(|_| ())
            } else {
                Ok(())
            };
            mode(home.job(2).root().to_owned(), 0o700);
            match (made, again) {
                (Ok(store), _) => {
                    let good = store.entry(1).unwrap().unwrap();
                    assert_eq!(good.job.state, State::Succeeded, "{odd}");
                }
                (Err(first), again) => failed.push(format!("{odd}: {first}; again: {again:?}")),
            }
        }
        assert!(failed.is_empty(), "{failed:#?}");
    }

    #[test]
    fn after_a_folder_with_the_highest_number_jobs_are_still_accepted() {
        let folder = TempDir::new("rebuild-huge");
        let home = Home::new(folder.path().to_owned());
        job(&home, 1, 0, None, None);
        job(&home, i64::MAX, 0, None, None);
        let mut store = put_together(&home).unwrap();
        let new = crate::ports::NewJob {
            request_id: "next".into(),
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
        let accepted = store.submit(&new, 1, Box::new(|_| Ok(())));
        assert!(accepted.is_ok(), "{:?}", accepted.err());
    }

    #[test]
    fn whoever_was_only_asked_to_stop_is_not_killed_now() {
        let folder = TempDir::new("rebuild-terms");
        let home = Home::new(folder.path().to_owned());
        // It uses more than the limit that it was submitted with. Then it is
        // asked to end, and never forced to, however long that takes.
        job(&home, 1, 1, Some(&started_here()), None);
        let terms = crate::files::StopFile {
            grace_secs: 60,
            force: false,
        };
        disk::replace(&home.job(1).stop(1), &disk::to_json(&terms).unwrap()).unwrap();
        let held = lock::open(&home.job(1).lock()).unwrap();
        assert!(lock::try_lock(&held).unwrap());
        fs::write(home.ledger(), "nonsense").unwrap();
        let store = put_together(&home).unwrap();
        drop(held);
        let entry = store.entry(1).unwrap().unwrap();
        assert_eq!(entry.job.state, State::Stopping);
        let stop = entry.attempt.unwrap().stop.unwrap();
        assert_eq!((stop.force, stop.grace_secs), (false, 60), "{stop:?}");
    }

    #[test]
    fn a_run_that_goes_on_has_not_just_begun() {
        let hour = 3_600_000;
        let now: i64 = 1_800_000_000_000;
        let folder = TempDir::new("rebuild-begun");
        let home = Home::new(folder.path().to_owned());
        let start = StartPaper {
            started_at: now - 10 * hour,
            ..started_here()
        };
        job(&home, 1, 1, Some(&start), None);
        let found = look(&home).unwrap().remove(0);
        let up_ms = 100 * hour as u64;
        let run = entry(&found, true, &start.boot_id, up_ms, now)
            .attempt
            .unwrap();
        assert_eq!(run.started_at, Some(now - 10 * hour));
        let ran_ms = up_ms - run.began_ms;
        assert!(ran_ms >= 9 * hour as u64, "it seems to run for {ran_ms} ms");
    }

    #[test]
    fn the_environment_of_a_job_that_succeeded_is_deleted() {
        let folder = TempDir::new("rebuild-env");
        let home = Home::new(folder.path().to_owned());
        job(&home, 1, 1, Some(&started_here()), exited(0, false));
        fs::write(home.job(1).env(), r#"{"TOKEN":"secret"}"#).unwrap();
        let store = put_together(&home).unwrap();
        let state = store.entry(1).unwrap().unwrap().job.state;
        assert_eq!(state, State::Succeeded);
        assert!(store.unfinished().unwrap().is_empty(), "nobody looks again");
        assert!(!home.job(1).env().exists(), "there may be secrets in it");
    }

    #[test]
    fn a_running_job_without_a_spec_may_use_the_gpu() {
        let folder = TempDir::new("rebuild-gpu");
        let home = Home::new(folder.path().to_owned());
        job(&home, 1, 1, Some(&started_here()), None);
        fs::write(home.job(1).spec(), "nonsense").unwrap();
        let found = look(&home).unwrap().remove(0);
        let entry = entry(&found, true, &started_here().boot_id, 1, 1);
        assert!(
            entry.job.uses_gpu,
            "nobody knows, so a cancel must not kill it, and no GPU job may start next to it"
        );
    }

    #[test]
    fn what_was_in_front_of_an_empty_ledger_is_kept() {
        let folder = TempDir::new("rebuild-wal");
        let home = Home::new(folder.path().to_owned());
        job(&home, 1, 0, None, None);
        fs::write(home.ledger(), "").unwrap();
        // Everything since the last time that it was moved into the ledger.
        fs::write(home.root().join("ledger.db-wal"), "the last thousand lines").unwrap();
        drop(put_together(&home).unwrap());
        let kept = fs::read_dir(home.root())
            .unwrap()
            .map(|e| fs::read(e.unwrap().path()).unwrap_or_default())
            .any(|data| data == b"the last thousand lines");
        assert!(kept, "it was deleted");
    }

    #[test]
    fn output_that_was_kept_does_not_become_a_job() {
        let folder = TempDir::new("rebuild-kept");
        let home = Home::new(folder.path().to_owned());
        // `uninstall --keep-logs` has left this of job 1, which had succeeded.
        fs::create_dir_all(home.job(1).root()).unwrap();
        fs::write(home.job(1).log(1), "precious").unwrap();
        job(&home, 2, 1, Some(&started_here()), exited(0, false));
        let store = put_together(&home).unwrap();
        assert!(store.entry(2).unwrap().is_some());
        let ghost = store.entry(1).unwrap().map(|e| (e.job.state, e.job.reason));
        assert!(ghost.is_none(), "{ghost:?}");
    }

    #[test]
    fn nobody_is_told_to_submit_a_job_again_that_still_runs() {
        use std::os::unix::fs::PermissionsExt;
        let folder = TempDir::new("rebuild-shut");
        let home = Home::new(folder.path().to_owned());
        job(&home, 1, 1, Some(&started_here()), None);
        // As its command would.
        let held = lock::open(&home.job(1).lock()).unwrap();
        assert!(lock::try_lock(&held).unwrap());
        let mode = |mode| {
            let first = home.job(1);
            fs::set_permissions(first.root(), fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o000);
        let store = put_together(&home);
        mode(0o700);
        let job = store.unwrap().entry(1).unwrap().unwrap().job;
        assert!(lock::is_held(&home.job(1).lock()).unwrap());
        assert!(
            !job.reason.contains("submit it again"),
            "{:?}: {}",
            job.state,
            job.reason
        );
    }
}
