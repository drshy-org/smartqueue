//! The ledger: one SQLite file that only the daemon writes.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::PathBuf;
use std::time::Duration;

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior, params,
};

use crate::core::advice::{self, Other, Span};
use crate::core::crashes::Crashes;
use crate::core::gpu::Book;
use crate::core::load::RunLoad;
use crate::core::model::{Attempt, Job, JobId, Level, Line, Phase, State, Stop, StopWhy};
use crate::core::shares::{self, Shares};
use crate::folder;
use crate::logbook;
use crate::mac::sys::{self, random_id};
use crate::paths::Home;
use crate::ports::{
    Alarm, Entry, Event, NewJob, Past, PreviousBoot, Rebuilt, Records, Store, StoreError,
    Submitted, WriteFiles,
};
use crate::spare::Spare;

const SCHEMA: i64 = 1;

/// Far more runs of a kind than are ever compared.
const PAST_RUNS: u32 = 200;

/// No number of a job can be higher. JSON is read by programs that know no
/// whole numbers beyond this one.
pub const HIGHEST_JOB: JobId = 1 << 53;

const TABLES: &str = "
CREATE TABLE meta (
    only_row        INTEGER PRIMARY KEY CHECK (only_row = 1),
    schema          INTEGER NOT NULL,
    ledger_id       TEXT NOT NULL,
    boot_id         TEXT,
    clean_exit_boot TEXT,
    last_alive_at   INTEGER,
    -- How often anything has been written, see `Mark`.
    writes          INTEGER NOT NULL,
    -- All of these as JSON: always read and written as a whole.
    gpu_book        TEXT,
    alarms          TEXT,
    crashes         TEXT,
    rebuilt         TEXT
);
CREATE TABLE jobs (
    job_id         INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id     TEXT NOT NULL UNIQUE,
    command        TEXT NOT NULL,
    cwd            TEXT NOT NULL,
    need_mb        INTEGER NOT NULL,
    ask_mb         INTEGER NOT NULL,
    stop_mb        INTEGER,
    sent_need_mb   INTEGER NOT NULL,
    sent_stop_mb   INTEGER,
    remind_secs    INTEGER,
    level          TEXT NOT NULL,
    level_set      TEXT,
    can_stop       INTEGER NOT NULL,
    uses_gpu       INTEGER NOT NULL,
    state          TEXT NOT NULL,
    reason         TEXT NOT NULL,
    submitted_by   TEXT NOT NULL,
    memory_stops   INTEGER NOT NULL DEFAULT 0,
    interruptions  INTEGER NOT NULL DEFAULT 0,
    start_failures INTEGER NOT NULL DEFAULT 0,
    last_attempt   INTEGER NOT NULL DEFAULT 0,
    left_behind    INTEGER NOT NULL DEFAULT 0,
    submitted_at   INTEGER NOT NULL,
    queued_at      INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL,
    -- Where it stands in line. Those in ms count from the start of the machine.
    line_no        INTEGER NOT NULL,
    place          INTEGER,
    since_ms       INTEGER NOT NULL,
    passed_over    INTEGER NOT NULL DEFAULT 0,
    mem_kept_ms    INTEGER,
    -- For all of its shares. The name is from when there was only the GPU.
    gpu_kept_ms    INTEGER,
    -- Added later, see `ADDED`.
    let_go         INTEGER, -- the number of the run whose share is free again
    shares         TEXT,
    sent_shares    TEXT,
    passed_by      TEXT,
    kind           TEXT
);
CREATE INDEX jobs_by_state ON jobs (state, updated_at);
-- Also in `upgrade`.
CREATE INDEX jobs_by_kind ON jobs (kind, job_id) WHERE kind IS NOT NULL;
CREATE INDEX jobs_with_leftovers ON jobs (job_id) WHERE left_behind;
CREATE TABLE attempts (
    job_id         INTEGER NOT NULL REFERENCES jobs (job_id) ON DELETE CASCADE,
    n              INTEGER NOT NULL,
    phase          TEXT NOT NULL,
    boot_id        TEXT NOT NULL,
    supervisor_pid INTEGER,
    created_at     INTEGER NOT NULL,
    started_at     INTEGER,
    ended_at       INTEGER,
    exit_code      INTEGER,
    signal         INTEGER,
    asked_mb       INTEGER NOT NULL,
    held_mb        INTEGER NOT NULL,
    peak_mb        INTEGER NOT NULL,
    began_ms       INTEGER NOT NULL,
    -- Added later.
    load           TEXT,
    os_build       TEXT,
    partly_seen    INTEGER,
    PRIMARY KEY (job_id, n)
);
-- The first line of defence against two copies of a job.
CREATE UNIQUE INDEX one_active_attempt ON attempts (job_id)
    WHERE phase IN ('starting', 'running');
CREATE TABLE stops (
    job_id     INTEGER NOT NULL,
    n          INTEGER NOT NULL,
    why        TEXT NOT NULL,
    who        TEXT NOT NULL,
    force      INTEGER NOT NULL,
    grace_secs INTEGER NOT NULL,
    numbers    TEXT NOT NULL,
    asked_at   INTEGER NOT NULL,
    done_at    INTEGER,
    PRIMARY KEY (job_id, n),
    FOREIGN KEY (job_id, n) REFERENCES attempts (job_id, n) ON DELETE CASCADE
);
CREATE TABLE events (
    event_id INTEGER PRIMARY KEY,
    at       INTEGER NOT NULL,
    job_id   INTEGER,
    kind     TEXT NOT NULL,
    text     TEXT NOT NULL
);
CREATE INDEX events_by_job ON events (job_id);
CREATE INDEX events_by_time ON events (at);
";

/// What earlier ledgers do not have yet: table, column, and what it holds.
/// Nothing is ever taken away or changed, and all of these may be empty, so an
/// earlier version still finds its way, should it be put back.
const ADDED: [(&str, &str, &str); 8] = [
    ("jobs", "shares", "TEXT"),
    ("jobs", "sent_shares", "TEXT"),
    ("jobs", "passed_by", "TEXT"),
    ("jobs", "kind", "TEXT"),
    ("jobs", "let_go", "INTEGER"),
    ("attempts", "load", "TEXT"),
    ("attempts", "os_build", "TEXT"),
    ("attempts", "partly_seen", "INTEGER"),
];

pub struct SqliteStore {
    db: Connection,
    ledger_id: String,
    path: PathBuf,
    /// The number of the file that was opened.
    file: u64,
    mark: Mark,
    spare: Spare,
}

/// How far the ledger had got, in a file of its own. SQLite takes a ledger that
/// has lost its latest changes for a healthy one, only an older one. Then jobs
/// that run would be unknown, and others would run a second time.
///
/// It is written after the ledger and need not reach the drive at once, so it
/// can be behind, which does no harm. It is never ahead.
struct Mark {
    file: Option<fs::File>,
    path: PathBuf,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Reached {
    writes: i64,
    /// The highest number that a job has ever had.
    job: JobId,
}

impl Mark {
    fn new(home: &Home) -> Self {
        Mark {
            file: None,
            path: home.mark(),
        }
    }

    /// Nonsense counts as nothing.
    fn read(&self) -> Reached {
        let text = fs::read_to_string(&self.path).unwrap_or_default();
        let numbers: Vec<i64> = text
            .split_whitespace()
            .map_while(|n| n.parse().ok().filter(|n| (0..=HIGHEST_JOB).contains(n)))
            .collect();
        match numbers[..] {
            [writes, job, sum] if writes + job == sum => Reached { writes, job },
            _ => Reached::default(),
        }
    }

    /// Always as long, and in the same place, so it hardly ever needs room.
    fn write(&mut self, reached: Reached) {
        if self.file.is_none() {
            let mut how = fs::OpenOptions::new();
            how.write(true).create(true).truncate(false).mode(0o600);
            self.file = how.open(&self.path).ok();
        }
        if let Some(file) = &self.file {
            let Reached { writes, job } = reached;
            let text = format!("{writes:016} {job:016} {:016}\n", writes + job);
            let _ = file.write_all_at(text.as_bytes(), 0);
        }
    }
}

const TWICE: &str = "twice: ";

/// Whoever uses the ledger has found that it makes no sense, and ends, so that
/// it is repaired at the next start. If it looks healthy then, that does not
/// help. So the second time within an hour it is damaged, whatever it looks
/// like. The first time may have been an accident in our own memory.
pub fn note_damage(home: &Home, why: &str) {
    let written = fs::metadata(home.damage()).and_then(|m| m.modified());
    let age = written.ok().and_then(|t| t.elapsed().ok());
    let twice = age.is_some_and(|a| a < Duration::from_secs(3_600));
    let text = format!("{}{why}", if twice { TWICE } else { "" });
    let _ = crate::mac::disk::replace(&home.damage(), text.as_bytes());
}

fn damaged_twice(home: &Home) -> Option<String> {
    let text = fs::read_to_string(home.damage()).ok()?;
    text.strip_prefix(TWICE).map(str::to_owned)
}

/// Before anything else: only the version that has written it knows what belongs
/// into it, so what we do not find there is neither added nor damage. Whatever
/// else is wrong is noticed later.
fn leave_newer_ones_alone(home: &Home) -> Result<(), StoreError> {
    let db = Connection::open_with_flags(home.ledger(), OpenFlags::SQLITE_OPEN_READ_ONLY);
    let schema = db.and_then(|db| db.query_row("SELECT schema FROM meta", [], |r| r.get(0)));
    match schema {
        Ok(schema) if schema > SCHEMA => Err(StoreError::TooNew(schema)),
        _ => Ok(()),
    }
}

fn ended(db: &Connection) -> Result<Vec<(JobId, i64, u32)>, StoreError> {
    let mut query = db.prepare_cached(
        "SELECT job_id, updated_at, last_attempt FROM jobs
         WHERE state IN ('succeeded', 'failed', 'interrupted', 'gave_up', 'cancelled')
               AND NOT left_behind
         ORDER BY updated_at, job_id",
    )?;
    let all = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(all.collect::<rusqlite::Result<_>>()?)
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        use rusqlite::Error::{
            FromSqlConversionFailure, IntegralValueOutOfRange, InvalidColumnName,
            InvalidColumnType, QueryReturnedNoRows,
        };
        use rusqlite::ErrorCode::{DatabaseCorrupt, NotADatabase, Unknown};
        let missing = |t: &str| t.contains("no such") || t.contains("has no column");
        let is_broken = match &error {
            rusqlite::Error::SqliteFailure(e, text) => {
                matches!(e.code, DatabaseCorrupt | NotADatabase)
                    || e.code == Unknown && text.as_deref().is_some_and(missing)
            }
            rusqlite::Error::SqlInputError { msg, .. } => missing(msg),
            FromSqlConversionFailure(..)
            | IntegralValueOutOfRange(..)
            | InvalidColumnName(..)
            | InvalidColumnType(..)
            | QueryReturnedNoRows => true,
            _ => false,
        };
        if is_broken {
            StoreError::Broken(error.to_string())
        } else {
            StoreError::CannotSave(error.to_string())
        }
    }
}

fn broken(what: impl Into<String>) -> StoreError {
    StoreError::Broken(what.into())
}

impl SqliteStore {
    /// `jobs_exist`: there are job folders already. An empty ledger next to
    /// them has been lost, and must not be taken for a fresh installation.
    pub fn open(home: &Home, jobs_exist: bool) -> Result<Self, StoreError> {
        match Self::open_once(home, jobs_exist) {
            // Not even reading works if there is no room for what comes with it.
            Err(StoreError::CannotSave(_)) if Spare::new(home).give_up() => {
                Self::open_once(home, jobs_exist)
            }
            opened => opened,
        }
    }

    /// Whether anything can be written at all.
    pub fn try_to_write(&mut self) -> Result<(), StoreError> {
        self.write(|_| Ok(()))
    }

    /// Which jobs had ended before this time, the first to end first, from a
    /// ledger that nobody can write to, not even to open it as usual. What was
    /// written last may be missing.
    /// The last number says which run was the last one.
    pub fn ended_before(home: &Home, time: i64) -> Result<Vec<(JobId, i64, u32)>, StoreError> {
        let mut uri = String::from("file:");
        for &byte in home.ledger().as_os_str().as_bytes() {
            if byte.is_ascii_alphanumeric() || b"/-_.".contains(&byte) {
                uri.push(byte.into());
            } else {
                uri.push_str(&format!("%{byte:02x}"));
            }
        }
        let how = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI;
        let db = Connection::open_with_flags(uri + "?immutable=1", how)?;
        let mut ended = ended(&db)?;
        ended.retain(|(_, at, _)| *at < time);
        Ok(ended)
    }

    fn open_once(home: &Home, jobs_exist: bool) -> Result<Self, StoreError> {
        let is_empty = fs::metadata(home.ledger()).map_or(true, |m| m.len() == 0);
        if is_empty && jobs_exist {
            return Err(StoreError::Lost);
        }
        leave_newer_ones_alone(home)?;
        let mut store = Self::connect(home)?;
        if store.has_no_tables()? {
            // Not by the size: a first start that was cut off leaves an empty
            // ledger that already has a few pages.
            if jobs_exist {
                return Err(StoreError::Lost);
            }
            store.ledger_id = random_id();
            let (ledger_id, mut before) = (store.ledger_id.clone(), store.mark.read());
            // Output that somebody has kept from earlier is not mixed up with
            // that of new jobs.
            before.job = before.job.max(last_folder(home));
            store.write(|tx| create(tx, &ledger_id, before))?;
        }
        store.count_writes()?;
        store.upgrade(home)?;
        store.check()?;
        let (now, before) = (reached(&store.db)?, store.mark.read());
        if now.writes < before.writes || now.job < before.job {
            return Err(broken(format!(
                "its latest changes are missing: it ends with change {} and job {}, and there have been {} and {}",
                now.writes, now.job, before.writes, before.job
            )));
        }
        store.compare_with_folders(home, now.job)?;
        match damaged_twice(home) {
            Some(why) => Err(broken(why)),
            None => Ok(store),
        }
    }

    /// Somebody may have put a copy from yesterday back in its place, together
    /// with its mark. Whatever has happened since is in the job folders, and
    /// some of it would happen a second time.
    fn compare_with_folders(&mut self, home: &Home, last_job: JobId) -> Result<(), StoreError> {
        let mut highest = last_job;
        let mut jobs = folder::jobs(home).unwrap_or_default();
        jobs.retain(|&job| job > last_job);
        for job in jobs {
            let traces = folder::traces(home, job);
            if traces.is_empty {
                continue;
            }
            highest = job;
            if !traces.is_known || folder::is_copy(home, job) {
                continue;
            }
            // A submission that was cut off leaves a folder as well, but only
            // one, since the next one gets the same number.
            if traces.is_accepted || job > last_job + 1 {
                return Err(broken(format!(
                    "its latest changes are missing: it ends with job {last_job}, and there has been a job {job}"
                )));
            }
            logbook::line(&format!(
                "job {job} was submitted and is not in the ledger; whoever did it got no answer, unless the ledger is an old copy. Its folder stays, and its number is not used again"
            ));
        }
        // Also those that have ended: they may have been retried since.
        for (job, last) in self.last_runs()? {
            let run = folder::traces(home, job).last_run;
            if run > last {
                return Err(broken(format!(
                    "its latest changes are missing: for job {job} it ends with run {last}, and there has been a run {run}"
                )));
            }
        }
        if highest > last_job {
            // New jobs do not get the number of a folder that is in use.
            self.write(|tx| Ok(skip_to(tx, highest)?))?;
        }
        Ok(())
    }

    fn last_runs(&self) -> Result<Vec<(JobId, u32)>, StoreError> {
        let mut all = self.db.prepare("SELECT job_id, last_attempt FROM jobs")?;
        let all = all.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(all.collect::<rusqlite::Result<_>>()?)
    }

    /// The first ledgers did not count their changes.
    fn count_writes(&mut self) -> Result<(), StoreError> {
        let has_it = "SELECT count(*) FROM pragma_table_info('meta') WHERE name = 'writes'";
        if self.db.query_row(has_it, [], |r| r.get::<_, i64>(0))? == 0 {
            let add = "ALTER TABLE meta ADD COLUMN writes INTEGER NOT NULL DEFAULT 0";
            self.db.execute_batch(add)?;
        }
        Ok(())
    }

    /// Add what an earlier version did not have yet. Before that, a copy is made
    /// of the ledger as it is. Without the copy nothing is changed.
    fn upgrade(&mut self, home: &Home) -> Result<(), StoreError> {
        let mut missing = Vec::new();
        for (table, column, holds) in ADDED {
            let has_it: bool = self.db.query_row(
                "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
                [table, column],
                |r| r.get(0),
            )?;
            if !has_it {
                missing.push(format!("ALTER TABLE {table} ADD COLUMN {column} {holds};"));
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        let copy = self.copy_before_upgrade(home)?;
        // Not as another change of ours: whether its latest changes are missing
        // is only looked at afterwards.
        let all = format!(
            "BEGIN IMMEDIATE; {}
             CREATE INDEX IF NOT EXISTS jobs_by_kind ON jobs (kind, job_id)
                 WHERE kind IS NOT NULL;
             COMMIT;",
            missing.concat()
        );
        self.db.execute_batch(&all)?;
        logbook::line(&format!(
            "the ledger was brought up to date; as it was before, it is kept in {}; unless the disk is nearly full, no old jobs or logs are deleted for a day",
            copy.display()
        ));
        Ok(())
    }

    fn copy_before_upgrade(&self, home: &Home) -> Result<PathBuf, StoreError> {
        let cannot = |e: io::Error| StoreError::CannotSave(e.to_string());
        let path = home.ledger_before_upgrade();
        // It gets its name when it is complete.
        let unfinished = path.with_extension("db.new.0");
        match fs::remove_file(&unfinished) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(cannot(error)),
            _ => {}
        }
        // Created with the right permissions before SQLite writes to it.
        let mut how = fs::OpenOptions::new();
        how.write(true).create_new(true).mode(0o600);
        how.open(&unfinished).map_err(cannot)?;
        let name = unfinished.to_string_lossy();
        let copied = self.db.execute("VACUUM INTO ?1", [&*name]);
        let kept = copied.map_err(StoreError::from).and_then(|_| {
            let file = fs::File::open(&unfinished).map_err(cannot)?;
            file.sync_all().map_err(cannot)?;
            fs::rename(&unfinished, &path).map_err(cannot)?;
            crate::mac::disk::sync_folder(home.root()).map_err(cannot)
        });
        if kept.is_err() {
            let _ = fs::remove_file(&unfinished);
        }
        kept.map(|()| path)
    }

    /// Start anew with these jobs, after [`SqliteStore::set_aside`]. Until all
    /// of them are in, the ledger counts as lost.
    pub fn rebuild(
        home: &Home,
        ledger_id: String,
        entries: &[Entry],
        book: &Book,
        rebuilt: &Rebuilt,
    ) -> Result<Self, StoreError> {
        let mut store = Self::connect(home)?;
        let mut before = store.mark.read();
        before.job = before.job.max(last_folder(home));
        store.write(|tx| {
            create(tx, &ledger_id, before)?;
            tx.execute(
                "UPDATE meta SET gpu_book = ?1, rebuilt = ?2",
                params![json(book)?, json(rebuilt)?],
            )?;
            for entry in entries {
                insert(tx, &entry.job)?;
                save_entry(tx, entry)?;
            }
            let event = Event {
                kind: "rebuilt",
                text: rebuilt.text.clone(),
            };
            Ok(add_event(tx, rebuilt.at, None, &event)?)
        })?;
        store.ledger_id = ledger_id;
        store.check()?;
        let _ = fs::remove_file(home.damage());
        Ok(store)
    }

    /// Give a ledger that is of no use another name, so that somebody can look
    /// at it. Returns that name if there is anything to look at.
    pub fn set_aside(home: &Home, why: &StoreError, now: i64) -> io::Result<Option<PathBuf>> {
        let path = home.ledger();
        let with = |path: &PathBuf, ending: &str| {
            let mut name = path.clone().into_os_string();
            name.push(ending);
            PathBuf::from(name)
        };
        let old = path.with_file_name(format!("ledger.broken-{now}.db"));
        let is_empty = |path: &PathBuf| fs::metadata(path).is_ok_and(|m| m.len() == 0);
        // It has tables but no jobs, or not even that.
        let nothing_in_it = matches!(why, StoreError::Lost) && fs::exists(&path)?;
        let mut kept = None;
        // The ledger itself goes first. Without its other files it could look
        // healthy, and yet lack what has happened last.
        for ending in ["", "-wal", "-shm"] {
            let from = with(&path, ending);
            let nothing = is_empty(&from) || ending.is_empty() && nothing_in_it;
            let done = if nothing || ending == "-shm" {
                fs::remove_file(from)
            } else {
                let to = with(&old, ending);
                let done = fs::rename(from, &to);
                if done.is_ok() {
                    kept.get_or_insert(to);
                }
                done
            };
            match done {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        crate::mac::disk::sync_folder(home.root())?;
        Ok(kept)
    }

    fn connect(home: &Home) -> Result<Self, StoreError> {
        let path = home.ledger();
        // Created with the right permissions before SQLite writes to it.
        let file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .and_then(|f| f.metadata())
            .map_err(|e| StoreError::CannotSave(e.to_string()))?
            .ino();
        let db = Connection::open_with_flags(
            &path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        db.busy_timeout(Duration::from_secs(2))?;
        Self::configure(&db)?;
        Ok(SqliteStore {
            db,
            ledger_id: String::new(),
            path,
            file,
            mark: Mark::new(home),
            spare: Spare::new(home),
        })
    }

    fn has_no_tables(&self) -> Result<bool, StoreError> {
        Ok(self.db.query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM sqlite_master WHERE name NOT LIKE 'sqlite_%')",
            [],
            |r| r.get(0),
        )?)
    }

    fn check(&mut self) -> Result<(), StoreError> {
        let health: String = self
            .db
            // Not the quick one: that would not notice a wrong index, and the
            // same request would be accepted twice.
            .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))?;
        if health != "ok" {
            return Err(broken(health));
        }
        let (schema, ledger_id) =
            self.db
                .query_row("SELECT schema, ledger_id FROM meta", [], |r| {
                    Ok((r.get::<_, i64>(0)?, r.get(1)?))
                })?;
        if schema > SCHEMA {
            return Err(StoreError::TooNew(schema));
        }
        self.ledger_id = ledger_id;
        // Every line has to make sense as well, or it would be in the way later.
        self.unfinished()?;
        self.finished(None, u32::MAX)?;
        self.totals()?;
        self.last_numbers()?;
        self.meta_value::<Book>("gpu_book")?;
        self.alarms()?;
        self.crashes()?;
        self.rebuilt()?;
        self.db.query_row(
            "SELECT count(at) + count(job_id) + count(kind) + count(text) FROM events",
            [],
            |r| r.get::<_, i64>(0),
        )?;
        Ok(())
    }

    /// Whatever is kept there is found again or begun anew by itself, so it is
    /// no reason to stop if it cannot be understood.
    fn meta_value<T: serde::de::DeserializeOwned>(
        &self,
        column: &str,
    ) -> Result<Option<T>, StoreError> {
        let text: Option<String> =
            self.db
                .query_row(&format!("SELECT {column} FROM meta"), [], |r| r.get(0))?;
        Ok(text.and_then(|t| serde_json::from_str(&t).ok()))
    }

    /// Do all of this or nothing. If the disk is full, once more with the room
    /// that was set aside for it.
    fn write<T>(
        &mut self,
        mut what: impl FnMut(&Transaction) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        // SQLite would go on writing into a file that nobody can find any more.
        if fs::metadata(&self.path).map_or(true, |m| m.ino() != self.file) {
            return Err(broken("its file has been removed"));
        }
        let db = &mut self.db;
        let mut once = || {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let result = what(&tx)?;
            tx.execute("UPDATE meta SET writes = writes + 1", [])?;
            let reached = reached(&tx)?;
            tx.commit()?;
            Ok((result, reached))
        };
        let done = match once() {
            Err(StoreError::CannotSave(_)) if self.spare.give_up() => once(),
            result => result,
        };
        let (result, reached) = done?;
        self.mark.write(reached);
        Ok(result)
    }

    /// Ask for every write to reach the drive, then check that SQLite agreed.
    fn configure(db: &Connection) -> Result<(), StoreError> {
        db.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = FULL;
             PRAGMA fullfsync = ON;
             PRAGMA checkpoint_fullfsync = ON;
             PRAGMA foreign_keys = ON;",
        )?;
        let mode: String = db.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(broken(format!("journal_mode is {mode}, expected wal")));
        }
        for (name, expected) in [
            ("synchronous", 2),
            ("fullfsync", 1),
            ("checkpoint_fullfsync", 1),
            ("foreign_keys", 1),
        ] {
            let value: i64 = db.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))?;
            if value != expected {
                return Err(broken(format!("{name} is {value}, expected {expected}")));
            }
        }
        // 3.51.3 fixes a bug that could damage a ledger in WAL mode.
        if rusqlite::version_number() < 3_051_003 {
            return Err(broken(format!("SQLite {} is too old", rusqlite::version())));
        }
        Ok(())
    }
}

fn parsed<T>(value: Option<T>, column: &'static str) -> rusqlite::Result<T> {
    value.ok_or_else(|| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            format!("unknown value in {column}").into(),
        )
    })
}

const JOB_COLUMNS: &str = "job_id, request_id, command, cwd, need_mb, ask_mb, stop_mb, \
     sent_need_mb, sent_stop_mb, remind_secs, level, level_set, can_stop, uses_gpu, state, \
     reason, submitted_by, memory_stops, interruptions, start_failures, last_attempt, left_behind, let_go, submitted_at, \
     queued_at, updated_at, line_no, place, since_ms, passed_over, mem_kept_ms, gpu_kept_ms, shares, sent_shares, passed_by, kind";

fn whole(row: &Row<'_>, column: &str) -> rusqlite::Result<u64> {
    Ok(row.get::<_, i64>(column)?.unsigned_abs())
}

fn maybe(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<u64>> {
    Ok(row.get::<_, Option<i64>>(column)?.map(i64::unsigned_abs))
}

/// SQLite has only signed numbers.
fn number(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// Something kept as JSON, if anything is.
fn from_json<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    column: &'static str,
) -> rusqlite::Result<Option<T>> {
    let text: Option<String> = row.get(column)?;
    text.map(|text| parsed(serde_json::from_str(&text).ok(), column))
        .transpose()
}

fn read_job(row: &Row<'_>) -> rusqlite::Result<Job> {
    let command: String = row.get("command")?;
    let state: String = row.get("state")?;
    let level: String = row.get("level")?;
    let level_set: Option<String> = row.get("level_set")?;
    let uses_gpu: bool = row.get("uses_gpu")?;
    let shares: Option<Shares> = from_json(row, "shares")?;
    let passed_over: u32 = row.get("passed_over")?;
    let passed_by: BTreeSet<JobId> = from_json(row, "passed_by")?.unwrap_or_default();
    Ok(Job {
        id: row.get("job_id")?,
        request_id: row.get("request_id")?,
        command: parsed(serde_json::from_str(&command).ok(), "command")?,
        cwd: row.get("cwd")?,
        need_mb: whole(row, "need_mb")?,
        ask_mb: whole(row, "ask_mb")?,
        stop_mb: maybe(row, "stop_mb")?,
        sent_need_mb: whole(row, "sent_need_mb")?,
        sent_stop_mb: maybe(row, "sent_stop_mb")?,
        remind_secs: maybe(row, "remind_secs")?,
        level: parsed(Level::parse(&level), "level")?,
        level_set: match level_set {
            Some(text) => Some(parsed(Level::parse(&text), "level_set")?),
            None => None,
        },
        can_stop: row.get("can_stop")?,
        uses_gpu,
        // From before there were shares.
        shares: shares
            .unwrap_or_else(|| shares::complete(&Shares::new(), uses_gpu, shares::GPU_DEFAULT)),
        sent_shares: from_json(row, "sent_shares")?.unwrap_or_default(),
        kind: row.get("kind")?,
        state: parsed(State::parse(&state), "state")?,
        reason: row.get("reason")?,
        submitted_by: row.get("submitted_by")?,
        memory_stops: row.get("memory_stops")?,
        interruptions: row.get("interruptions")?,
        start_failures: row.get("start_failures")?,
        last_attempt: row.get("last_attempt")?,
        left_behind: row.get("left_behind")?,
        // An earlier version does not know this and leaves it as it is, whatever
        // becomes of the job.
        let_go: row.get("left_behind")?
            && row.get::<_, Option<u32>>("let_go")? == Some(row.get("last_attempt")?),
        submitted_at: row.get("submitted_at")?,
        queued_at: row.get("queued_at")?,
        updated_at: row.get("updated_at")?,
        line: Line {
            number: row.get("line_no")?,
            place: row.get("place")?,
            since_ms: whole(row, "since_ms")?,
            passed_over,
            // An earlier version knows only the number and has begun anew.
            passed_by: if passed_by.len() > passed_over as usize {
                BTreeSet::new()
            } else {
                passed_by
            },
            mem_kept_ms: maybe(row, "mem_kept_ms")?,
            shares_kept_ms: maybe(row, "gpu_kept_ms")?,
        },
    })
}

fn read_attempt(row: &Row<'_>) -> rusqlite::Result<Attempt> {
    let phase: String = row.get("phase")?;
    let stop = match row.get::<_, Option<String>>("why")? {
        None => None,
        Some(why) => Some(Stop {
            why: parsed(StopWhy::parse(&why), "why")?,
            who: row.get("who")?,
            force: row.get("force")?,
            grace_secs: row.get("grace_secs")?,
            numbers: row.get("numbers")?,
            asked_at: row.get("asked_at")?,
            done_at: row.get("done_at")?,
        }),
    };
    Ok(Attempt {
        n: row.get("n")?,
        phase: parsed(Phase::parse(&phase), "phase")?,
        boot_id: row.get("boot_id")?,
        supervisor_pid: row.get("supervisor_pid")?,
        created_at: row.get("created_at")?,
        started_at: row.get("started_at")?,
        ended_at: row.get("ended_at")?,
        exit_code: row.get("exit_code")?,
        signal: row.get("signal")?,
        stop,
        asked_mb: whole(row, "asked_mb")?,
        held_mb: whole(row, "held_mb")?,
        peak_mb: whole(row, "peak_mb")?,
        partly_seen: row.get::<_, Option<bool>>("partly_seen")? == Some(true),
        began_ms: whole(row, "began_ms")?,
    })
}

fn entry_of(db: &Connection, job: Job) -> rusqlite::Result<Entry> {
    let attempt = db
        .prepare_cached(
            "SELECT a.*, s.why, s.who, s.force, s.grace_secs, s.numbers, s.asked_at, s.done_at
             FROM attempts a LEFT JOIN stops s ON s.job_id = a.job_id AND s.n = a.n
             WHERE a.job_id = ?1 AND a.n = ?2",
        )?
        .query_row(params![job.id, job.last_attempt], read_attempt)
        .optional()?;
    Ok(Entry { job, attempt })
}

fn json(value: &impl serde::Serialize) -> Result<String, StoreError> {
    serde_json::to_string(value).map_err(|e| StoreError::CannotSave(e.to_string()))
}

/// Which macOS ran then. Only known for the present start of the machine.
fn os_build_during(boot_id: &str) -> Option<String> {
    let is_now = sys::boot_id().is_ok_and(|now| now == boot_id);
    is_now.then(|| sys::os_build().ok()).flatten()
}

fn save_line(db: &Connection, job: JobId, line: &Line) -> Result<(), StoreError> {
    db.prepare_cached(
        "UPDATE jobs SET line_no = ?2, place = ?3, since_ms = ?4, passed_over = ?5,
                mem_kept_ms = ?6, gpu_kept_ms = ?7, passed_by = ?8
         WHERE job_id = ?1",
    )?
    .execute(params![
        job,
        line.number,
        line.place,
        number(line.since_ms),
        line.passed_over,
        line.mem_kept_ms.map(number),
        line.shares_kept_ms.map(number),
        json(&line.passed_by)?,
    ])?;
    Ok(())
}

fn add_event(db: &Connection, now: i64, job: Option<JobId>, event: &Event) -> rusqlite::Result<()> {
    db.prepare_cached("INSERT INTO events (at, job_id, kind, text) VALUES (?1, ?2, ?3, ?4)")?
        .execute(params![now, job, event.kind, event.text])?;
    Ok(())
}

/// It goes on where the one `before` has ended. A number that somebody still
/// knows must not come to mean another job.
fn create(tx: &Transaction, ledger_id: &str, before: Reached) -> Result<(), StoreError> {
    tx.execute_batch(TABLES)?;
    tx.execute(
        "INSERT INTO meta (only_row, schema, ledger_id, writes) VALUES (1, ?1, ?2, ?3)",
        params![SCHEMA, ledger_id, before.writes],
    )?;
    tx.execute(
        "INSERT INTO sqlite_sequence (name, seq) VALUES ('jobs', ?1)",
        [before.job],
    )?;
    Ok(())
}

/// The next job gets a higher number than this one.
fn skip_to(tx: &Transaction, job: JobId) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'jobs'",
        [job],
    )?;
    Ok(())
}

fn last_folder(home: &Home) -> JobId {
    let jobs = folder::jobs(home).unwrap_or_default();
    jobs.last().copied().unwrap_or(0)
}

fn reached(db: &Connection) -> rusqlite::Result<Reached> {
    db.prepare_cached(
        "SELECT writes, COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'jobs'), 0)
         FROM meta",
    )?
    .query_row([], |r| {
        Ok(Reached {
            writes: r.get(0)?,
            job: r.get(1)?,
        })
    })
}

/// Only what never changes. The rest is up to [`save_entry`].
fn insert(tx: &Transaction, job: &Job) -> Result<(), StoreError> {
    tx.prepare_cached(
        "INSERT INTO jobs (job_id, request_id, command, cwd, need_mb, ask_mb, sent_need_mb,
                           sent_stop_mb, level, can_stop, uses_gpu, state, reason, submitted_by,
                           submitted_at, queued_at, updated_at, line_no, since_ms, sent_shares, kind)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                 ?19, ?20, ?21)",
    )?
    .execute(params![
        job.id,
        job.request_id,
        json(&job.command)?,
        job.cwd,
        number(job.need_mb),
        number(job.ask_mb),
        number(job.sent_need_mb),
        job.sent_stop_mb.map(number),
        job.level.as_str(),
        job.can_stop,
        job.uses_gpu,
        job.state.as_str(),
        job.reason,
        job.submitted_by,
        job.submitted_at,
        job.queued_at,
        job.updated_at,
        job.line.number,
        number(job.line.since_ms),
        json(&job.sent_shares)?,
        job.kind,
    ])?;
    Ok(())
}

fn save_entry(tx: &Transaction, entry: &Entry) -> Result<(), StoreError> {
    let job = &entry.job;
    let changed = tx
        .prepare_cached(
            "UPDATE jobs SET state = ?2, reason = ?3, memory_stops = ?4, interruptions = ?5,
                start_failures = ?6, last_attempt = ?7, queued_at = ?8, updated_at = ?9,
                left_behind = ?10, need_mb = ?11, ask_mb = ?12, stop_mb = ?13,
                remind_secs = ?14, level_set = ?15, shares = ?16, let_go = ?17
             WHERE job_id = ?1",
        )?
        .execute(params![
            job.id,
            job.state.as_str(),
            job.reason,
            job.memory_stops,
            job.interruptions,
            job.start_failures,
            job.last_attempt,
            job.queued_at,
            job.updated_at,
            job.left_behind,
            number(job.need_mb),
            number(job.ask_mb),
            job.stop_mb.map(number),
            job.remind_secs.map(number),
            job.level_set.map(Level::as_str),
            json(&job.shares)?,
            job.let_go.then_some(job.last_attempt),
        ])?;
    if changed != 1 {
        return Err(StoreError::Contradiction(format!(
            "job {} is not in the ledger",
            job.id
        )));
    }
    save_line(tx, job.id, &job.line)?;
    if let Some(a) = &entry.attempt {
        tx.prepare_cached(
            "INSERT INTO attempts (job_id, n, phase, boot_id, supervisor_pid, created_at,
                                   started_at, ended_at, exit_code, signal,
                                   asked_mb, held_mb, peak_mb, began_ms, os_build,
                                   partly_seen)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)
             ON CONFLICT (job_id, n) DO UPDATE SET
                phase = excluded.phase, supervisor_pid = excluded.supervisor_pid,
                started_at = excluded.started_at, ended_at = excluded.ended_at,
                exit_code = excluded.exit_code, signal = excluded.signal,
                held_mb = excluded.held_mb, peak_mb = excluded.peak_mb,
                partly_seen = excluded.partly_seen",
        )?
        .execute(params![
            job.id,
            a.n,
            a.phase.as_str(),
            a.boot_id,
            a.supervisor_pid,
            a.created_at,
            a.started_at,
            a.ended_at,
            a.exit_code,
            a.signal,
            number(a.asked_mb),
            number(a.held_mb),
            number(a.peak_mb),
            number(a.began_ms),
            os_build_during(&a.boot_id),
            a.partly_seen,
        ])?;
        if let Some(s) = &a.stop {
            tx.prepare_cached(
                "INSERT INTO stops (job_id, n, why, who, force, grace_secs, numbers, asked_at,
                                    done_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT (job_id, n) DO UPDATE SET
                    why = excluded.why, who = excluded.who, force = excluded.force,
                    grace_secs = excluded.grace_secs, numbers = excluded.numbers,
                    asked_at = excluded.asked_at, done_at = excluded.done_at",
            )?
            .execute(params![
                job.id,
                a.n,
                s.why.as_str(),
                s.who,
                s.force,
                s.grace_secs,
                s.numbers,
                s.asked_at,
                s.done_at,
            ])?;
        }
    }
    Ok(())
}

impl Records for SqliteStore {
    fn save_load(&mut self, job: JobId, n: u32, load: &RunLoad) -> Result<(), StoreError> {
        let load = json(load)?;
        self.write(|tx| {
            tx.prepare_cached("UPDATE attempts SET load = ?3 WHERE job_id = ?1 AND n = ?2")?
                .execute(params![job, n, load])?;
            Ok(())
        })
    }
}

/// Reads what is only kept to be shown, while the scheduler goes on with its own
/// connection. It cannot change anything.
pub struct Reader {
    db: Connection,
}

impl Reader {
    pub fn open(home: &Home) -> Result<Self, StoreError> {
        let how = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(home.ledger(), how)?;
        db.busy_timeout(Duration::from_secs(1))?;
        Ok(Reader { db })
    }

    /// What the machine was like during this run.
    pub fn load(&self, job: JobId, n: u32) -> Result<Option<RunLoad>, StoreError> {
        let load = self
            .db
            .prepare("SELECT load FROM attempts WHERE job_id = ?1 AND n = ?2")?
            .query_row(params![job, n], |r| from_json(r, "load"))
            .optional()?;
        Ok(load.flatten())
    }

    /// The kinds that have been submitted last, with the latest job of each.
    pub fn kinds(&self, most: u32) -> Result<Vec<Job>, StoreError> {
        let mut query = self.db.prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE job_id IN (SELECT max(job_id) FROM jobs WHERE kind IS NOT NULL GROUP BY kind
                              ORDER BY 1 DESC LIMIT ?1)
             ORDER BY job_id DESC"
        ))?;
        let jobs = query.query_map([most], read_job)?;
        Ok(jobs.collect::<rusqlite::Result<_>>()?)
    }

    /// The latest runs of this kind that have succeeded, the last to end first.
    pub fn past(&self, kind: &str) -> Result<Past, StoreError> {
        // The present macOS, because another one may be faster or slower.
        let os_build = sys::os_build().ok();
        let mut query = self.db.prepare(
            "SELECT a.job_id, a.peak_mb, a.started_at, a.ended_at, a.os_build = ?2, a.partly_seen
             FROM jobs j JOIN attempts a ON a.job_id = j.job_id AND a.n = j.last_attempt
             WHERE j.kind = ?1 AND j.state = 'succeeded'
             ORDER BY a.ended_at DESC, a.job_id DESC LIMIT ?3",
        )?;
        let mut past = Past::default();
        let mut spans: Vec<(JobId, Span)> = Vec::new();
        let mut rows = query.query(params![kind, os_build, PAST_RUNS])?;
        while let Some(row) = rows.next()? {
            let peak_mb: u64 = whole(row, "peak_mb")?;
            let is_partly_seen = row.get::<_, Option<bool>>(5)? == Some(true);
            if is_partly_seen {
                // As far back as the others count.
                if past.peaks_mb.len() < advice::PEAKS {
                    past.at_least_mb = past.at_least_mb.max(peak_mb);
                }
            } else if peak_mb > 0 {
                // 0: it was over before anybody could look.
                past.peaks_mb.push(peak_mb);
            }
            let (from, to): (Option<i64>, Option<i64>) = (row.get(2)?, row.get(3)?);
            let is_same: Option<bool> = row.get(4)?;
            if let (Some(from), Some(to), Some(true)) = (from, to, is_same) {
                spans.push((row.get(0)?, Span { from, to }));
            }
        }
        let Some(first) = spans.iter().map(|(_, span)| span.from).min() else {
            return Ok(past);
        };
        let mut query = self.db.prepare(
            "SELECT a.job_id, a.started_at,
                    CASE WHEN a.phase IN ('starting', 'running') THEN ?3 ELSE a.ended_at END,
                    coalesce(j.kind = ?1, 0)
             FROM attempts a JOIN jobs j ON j.job_id = a.job_id
             WHERE a.started_at IS NOT NULL
                   AND (a.ended_at > ?2 OR a.phase IN ('starting', 'running'))",
        )?;
        let others = query.query_map(params![kind, first, i64::MAX], |row| {
            let (from, to): (i64, Option<i64>) = (row.get(1)?, row.get(2)?);
            let span = to.map(|to| Span { from, to });
            Ok((row.get(0)?, span, row.get(3)?))
        })?;
        let mut others: Vec<(JobId, Other)> = others
            .filter_map(|other| {
                let whole = other.map(|(job, span, same_kind)| {
                    span.map(|span| (job, Other { span, same_kind }))
                });
                whole.transpose()
            })
            .collect::<rusqlite::Result<_>>()?;
        others.sort_unstable_by_key(|(_, other)| other.span.from);
        let runs = spans.into_iter().map(|(job, span)| {
            let end = others.partition_point(|(_, other)| other.span.from < span.to);
            let meanwhile = others[..end]
                .iter()
                .filter(|(id, other)| *id != job && other.span.to > span.from)
                .map(|(_, other)| *other);
            (span, meanwhile.collect())
        });
        past.runs = runs.collect();
        Ok(past)
    }
}

impl Store for SqliteStore {
    fn ledger_id(&self) -> &str {
        &self.ledger_id
    }

    fn open_boot(
        &mut self,
        boot_id: &str,
        now_ms: u64,
        now: i64,
        open_book: &mut dyn FnMut(&PreviousBoot, &mut Book),
    ) -> Result<(PreviousBoot, Book), StoreError> {
        self.write(|tx| {
            let (boot, clean, book): (Option<String>, Option<String>, Option<String>) = tx
                .query_row(
                    "SELECT boot_id, clean_exit_boot, gpu_book FROM meta",
                    [],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )?;
            let restarted = boot.as_deref().is_some_and(|b| b != boot_id);
            let gpu_jobs: u32 = tx.query_row(
                // Whoever has a share of the GPU, whether it computes there or not,
                // and as long as anything of it keeps that. No other name fits here.
                "SELECT count(*) FROM jobs j
                 WHERE (uses_gpu OR shares LIKE '%\"gpu\":%') AND (left_behind AND let_go IS NOT last_attempt OR EXISTS
                       (SELECT 1 FROM attempts a WHERE a.job_id = j.job_id
                        AND a.phase IN ('starting', 'running') AND a.boot_id != ?1))",
                [boot_id],
                |r| r.get(0),
            )?;
            // What makes no sense is begun anew, with the caution that the caller
            // thinks right.
            let kept = book.as_ref().map(|text| serde_json::from_str(text));
            let book_lost = matches!(kept, Some(Err(_)));
            let mut book: Book = kept.and_then(Result::ok).unwrap_or_default();
            let previous = PreviousBoot {
                book_lost,
                last_clean: clean,
                boot_id: boot,
                gpu_jobs: if restarted { gpu_jobs } else { 0 },
            };
            open_book(&previous, &mut book);
            tx.execute(
                "UPDATE meta SET boot_id = ?1, clean_exit_boot = nullif(clean_exit_boot, ?1),
                    last_alive_at = ?2, gpu_book = ?3",
                params![boot_id, now, json(&book)?],
            )?;
            if restarted {
                tx.execute(
                    "UPDATE jobs SET since_ms = ?1, mem_kept_ms = NULL, gpu_kept_ms = NULL
                 WHERE state IN ('queued', 'requeued')",
                    [number(now_ms)],
                )?;
            }
            Ok((previous, book))
        })
    }

    fn record_clean_exit(&mut self, boot_id: &str, now: i64) -> Result<(), StoreError> {
        self.write(|tx| {
            tx.execute(
                "UPDATE meta SET clean_exit_boot = ?1, last_alive_at = ?2",
                params![boot_id, now],
            )?;
            Ok(())
        })
    }

    fn submit(
        &mut self,
        new: &NewJob,
        now: i64,
        mut write_files: WriteFiles,
    ) -> Result<Submitted, StoreError> {
        self.write(|tx| {
            let known = tx
                .query_row(
                    &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE request_id = ?1"),
                    [&new.request_id],
                    read_job,
                )
                .optional()?;
            if let Some(job) = known {
                return Ok(Submitted::Known(job));
            }
            tx.execute(
                "INSERT INTO jobs (request_id, command, cwd, need_mb, ask_mb, sent_need_mb, stop_mb,
                                   sent_stop_mb, remind_secs, level, can_stop, uses_gpu, state,
                                   reason, submitted_by, submitted_at, queued_at, updated_at,
                                   line_no, since_ms, shares, sent_shares, kind)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?4, ?5, ?5, ?6, ?7, ?8, ?9, 'queued',
                         'waiting to start', ?10, ?11, ?11, ?11, ?12, ?13, ?14, ?15, ?16)",
                params![
                    new.request_id,
                    json(&new.command)?,
                    new.cwd,
                    number(new.need_mb),
                    new.stop_mb.map(number),
                    new.remind_secs.map(number),
                    new.level.as_str(),
                    new.can_stop,
                    new.uses_gpu,
                    new.submitted_by,
                    now,
                    new.line.number,
                    number(new.line.since_ms),
                    json(&new.shares)?,
                    json(&new.sent_shares)?,
                    new.kind,
                ],
            )?;
            let id = tx.last_insert_rowid();
            write_files(id).map_err(|e| StoreError::CannotSave(e.to_string()))?;
            let event = Event {
                kind: "submitted",
                text: new.submitted_by.clone(),
            };
            add_event(tx, now, Some(id), &event)?;
            let job = tx.query_row(
                &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE job_id = ?1"),
                [id],
                read_job,
            )?;
            Ok(Submitted::New(job))
        })
    }

    fn by_request(&self, request_id: &str) -> Result<Option<Job>, StoreError> {
        Ok(self
            .db
            .prepare_cached(&format!(
                "SELECT {JOB_COLUMNS} FROM jobs WHERE request_id = ?1"
            ))?
            .query_row([request_id], read_job)
            .optional()?)
    }

    fn save(&mut self, entry: &Entry, event: Option<&Event>, now: i64) -> Result<(), StoreError> {
        self.write(|tx| {
            save_entry(tx, entry)?;
            if let Some(event) = event {
                add_event(tx, now, Some(entry.job.id), event)?;
            }
            Ok(())
        })
    }

    fn save_lines(&mut self, lines: &[(JobId, Line)]) -> Result<(), StoreError> {
        self.write(|tx| {
            for (job, line) in lines {
                save_line(tx, *job, line)?;
            }
            Ok(())
        })
    }

    fn last_numbers(&self) -> Result<(i64, i64), StoreError> {
        Ok(self.db.query_row(
            "SELECT COALESCE(max(line_no), 0), COALESCE(max(place), 0) FROM jobs",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }

    fn save_book(
        &mut self,
        book: &Book,
        event: Option<&Event>,
        now: i64,
    ) -> Result<(), StoreError> {
        self.write(|tx| {
            tx.execute("UPDATE meta SET gpu_book = ?1", [json(book)?])?;
            if let Some(event) = event {
                add_event(tx, now, None, event)?;
            }
            Ok(())
        })
    }

    fn alarms(&self) -> Result<Vec<Alarm>, StoreError> {
        Ok(self.meta_value("alarms")?.unwrap_or_default())
    }

    fn save_alarms(
        &mut self,
        alarms: &[Alarm],
        events: &[(Option<JobId>, Event)],
        now: i64,
    ) -> Result<(), StoreError> {
        self.write(|tx| {
            tx.execute("UPDATE meta SET alarms = ?1", [json(&alarms)?])?;
            for (job, event) in events {
                add_event(tx, now, *job, event)?;
            }
            Ok(())
        })
    }

    fn unfinished(&self) -> Result<Vec<Entry>, StoreError> {
        let mut query = self.db.prepare_cached(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE state IN ('queued', 'running', 'stopping', 'requeued') OR left_behind
             ORDER BY job_id"
        ))?;
        let jobs = query
            .query_map([], read_job)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(jobs
            .into_iter()
            .map(|j| entry_of(&self.db, j))
            .collect::<rusqlite::Result<_>>()?)
    }

    fn entry(&self, id: JobId) -> Result<Option<Entry>, StoreError> {
        let job = self
            .db
            .prepare_cached(&format!("SELECT {JOB_COLUMNS} FROM jobs WHERE job_id = ?1"))?
            .query_row([id], read_job)
            .optional()?;
        Ok(job.map(|j| entry_of(&self.db, j)).transpose()?)
    }

    fn finished(&self, state: Option<State>, limit: u32) -> Result<Vec<Entry>, StoreError> {
        let mut query = self.db.prepare_cached(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs
             WHERE state IN ('succeeded', 'failed', 'interrupted', 'gave_up', 'cancelled')
                   AND (?1 IS NULL OR state = ?1)
             ORDER BY updated_at DESC, job_id DESC LIMIT ?2"
        ))?;
        let jobs = query
            .query_map(params![state.map(State::as_str), limit], read_job)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(jobs
            .into_iter()
            .map(|j| entry_of(&self.db, j))
            .collect::<rusqlite::Result<_>>()?)
    }

    fn totals(&self) -> Result<Vec<(State, u64)>, StoreError> {
        let mut query = self
            .db
            .prepare_cached("SELECT state, count(*) FROM jobs GROUP BY state")?;
        let totals = query
            .query_map([], |r| {
                let state: String = r.get(0)?;
                Ok((parsed(State::parse(&state), "state")?, r.get::<_, i64>(1)?))
            })?
            .map(|row| row.map(|(state, n)| (state, n.unsigned_abs())))
            .collect::<rusqlite::Result<_>>()?;
        Ok(totals)
    }

    fn ended(&self) -> Result<Vec<(JobId, i64)>, StoreError> {
        let ended = ended(&self.db)?.into_iter();
        Ok(ended.map(|(job, at, _)| (job, at)).collect())
    }

    fn forget(&mut self, jobs: &[JobId], before: i64) -> Result<(), StoreError> {
        self.write(|tx| {
            for job in jobs {
                let deleted = tx
                    .prepare_cached(
                        "DELETE FROM jobs
                         WHERE job_id = ?1 AND NOT left_behind AND state IN
                               ('succeeded', 'failed', 'interrupted', 'gave_up', 'cancelled')",
                    )?
                    .execute([job])?;
                if deleted > 0 {
                    tx.prepare_cached("DELETE FROM events WHERE job_id = ?1")?
                        .execute([job])?;
                }
            }
            tx.execute(
                "DELETE FROM events WHERE job_id IS NULL AND at < ?1",
                [before],
            )?;
            Ok(())
        })
    }

    fn crashes(&self) -> Result<Crashes, StoreError> {
        Ok(self.meta_value("crashes")?.unwrap_or_default())
    }

    fn save_crashes(&mut self, crashes: &Crashes) -> Result<(), StoreError> {
        self.write(|tx| {
            tx.execute("UPDATE meta SET crashes = ?1", [json(crashes)?])?;
            Ok(())
        })
    }

    fn rebuilt(&self) -> Result<Option<Rebuilt>, StoreError> {
        self.meta_value("rebuilt")
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::*;
    use crate::core::state;
    use crate::testing::TempDir;

    fn new_job(request_id: &str) -> NewJob {
        NewJob {
            request_id: request_id.into(),
            command: vec!["echo".into(), "a b".into(), "\u{e9}\n\"".into()],
            cwd: "/tmp".into(),
            need_mb: 100,
            stop_mb: Some(125),
            remind_secs: Some(60),
            level: Level::High,
            can_stop: true,
            uses_gpu: false,
            shares: Shares::from([("license".into(), 2)]),
            sent_shares: Shares::from([("license".into(), 2)]),
            kind: Some("work".into()),
            submitted_by: "tests".into(),
            line: Line {
                number: 7,
                since_ms: 5,
                ..Line::default()
            },
        }
    }

    fn accept(store: &mut SqliteStore, request_id: &str) -> Job {
        match store
            .submit(&new_job(request_id), 1, Box::new(|_| Ok(())))
            .unwrap()
        {
            Submitted::New(job) => job,
            Submitted::Known(job) => panic!("known already: {job:?}"),
        }
    }

    fn event() -> Event {
        Event {
            kind: "test",
            text: String::new(),
        }
    }

    fn home(dir: &TempDir) -> Home {
        Home::new(dir.path().to_owned())
    }

    #[test]
    fn everything_comes_back_after_reopening() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let mut store = SqliteStore::open(&home, false).unwrap();
        let id = store.ledger_id().to_owned();
        let mut job = accept(&mut store, "a");
        let mut run = state::begin(&mut job, "boot-1", 40, 2).unwrap();
        state::began(&mut job, &mut run, Some(77), 3).unwrap();
        let stop = Stop {
            why: StopWhy::Memory,
            who: "scheduler".into(),
            force: true,
            grace_secs: 3,
            numbers: "available 5 MB".into(),
            asked_at: 4,
            done_at: None,
        };
        state::request_stop(&mut job, &mut run, stop, 4).unwrap();
        let entry = Entry {
            job,
            attempt: Some(run),
        };
        store.save(&entry, Some(&event()), 5).unwrap();
        drop(store);
        let store = SqliteStore::open(&home, true).unwrap();
        assert_eq!(store.ledger_id(), id);
        assert_eq!(store.unfinished().unwrap(), std::slice::from_ref(&entry));
        assert_eq!(store.entry(entry.job.id).unwrap(), Some(entry));
        assert_eq!(store.entry(99).unwrap(), None);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(home.ledger()).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn the_same_request_is_accepted_once() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        let first = accept(&mut store, "a");
        let write = Box::new(|_| panic!("it has its files already"));
        let again = store.submit(&new_job("a"), 9, write);
        assert!(matches!(again.unwrap(), Submitted::Known(job) if job == first));
    }

    #[test]
    fn a_job_without_files_is_not_accepted_and_its_number_is_free() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        let (tell, seen) = std::sync::mpsc::channel();
        let write = Box::new(move |id| {
            tell.send(id).unwrap();
            Err(io::Error::from_raw_os_error(libc::ENOSPC))
        });
        let refused = store.submit(&new_job("a"), 1, write);
        assert!(matches!(refused, Err(StoreError::CannotSave(_))));
        assert!(store.unfinished().unwrap().is_empty());
        assert_eq!(accept(&mut store, "a").id, seen.recv().unwrap());
    }

    /// The disk is full, and what was set aside for the ledger is still there.
    fn on_a_full_disk(home: &Home, what: impl FnOnce()) {
        fs::write(home.spare(), "room").unwrap();
        crate::spare::PRETENDED_FREE_MB.set(Some(0));
        what();
        crate::spare::PRETENDED_FREE_MB.set(None);
        assert!(!home.spare().exists(), "it was given up");
    }

    #[test]
    fn a_job_whose_files_do_not_fit_is_not_accepted_when_the_spare_room_is_used() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let mut store = SqliteStore::open(&home, false).unwrap();
        on_a_full_disk(&home, || {
            let write = Box::new(|_| Err(io::Error::from_raw_os_error(libc::ENOSPC)));
            let answer = store.submit(&new_job("a"), 1, write).map(|_| ());
            // Its files were never written, so nobody may promise to run it.
            assert!(
                matches!(answer, Err(StoreError::CannotSave(_))),
                "accepted without its files: {answer:?}"
            );
        });
        assert!(store.unfinished().unwrap().is_empty());
    }

    #[test]
    fn the_ledger_itself_refuses_a_second_active_run() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        let mut job = accept(&mut store, "a");
        let first = state::begin(&mut job, "boot", 0, 1).unwrap();
        store
            .save(
                &Entry {
                    job: job.clone(),
                    attempt: Some(first),
                },
                Some(&event()),
                1,
            )
            .unwrap();
        let second = state::begin(&mut job, "boot", 0, 2).unwrap();
        assert!(
            store
                .save(
                    &Entry {
                        job,
                        attempt: Some(second)
                    },
                    Some(&event()),
                    2
                )
                .is_err()
        );
        assert_eq!(
            store.unfinished().unwrap()[0].job.last_attempt,
            1,
            "nothing of it was saved"
        );
    }

    #[test]
    fn a_lost_or_damaged_or_newer_ledger_is_not_used() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let path = home.ledger();
        assert!(matches!(
            SqliteStore::open(&home, true),
            Err(StoreError::Lost)
        ));
        drop(SqliteStore::open(&home, false).unwrap());
        let db = Connection::open(&path).unwrap();
        db.execute("UPDATE meta SET schema = 99", []).unwrap();
        drop(db);
        assert!(matches!(
            SqliteStore::open(&home, true),
            Err(StoreError::TooNew(99))
        ));
        fs::write(&path, vec![b'x'; 8192]).unwrap();
        assert!(matches!(
            SqliteStore::open(&home, true),
            Err(StoreError::Broken(_))
        ));
        fs::write(&path, b"").unwrap();
        assert!(matches!(
            SqliteStore::open(&home, true),
            Err(StoreError::Lost)
        ));
    }

    /// Put a finished run straight into the ledger.
    fn past_run(
        store: &mut SqliteStore,
        kind: Option<&str>,
        state: &str,
        span: (i64, i64),
    ) -> JobId {
        let name = format!("{kind:?} {state} {span:?}");
        let new = NewJob {
            kind: kind.map(str::to_owned),
            ..new_job(&name)
        };
        let written = store.submit(&new, 1, Box::new(|_| Ok(()))).unwrap();
        let Submitted::New(job) = written else {
            panic!("{name} twice");
        };
        let phase = if state == "running" { state } else { "ended" };
        let db = &store.db;
        db.execute(
            "INSERT INTO attempts (job_id, n, phase, boot_id, created_at, started_at, ended_at,
                                   asked_mb, held_mb, peak_mb, began_ms, os_build)
             VALUES (?1, 1, ?2, 'x', 0, ?3, ?4, 1, 1, ?5, 0, ?6)",
            params![
                job.id,
                phase,
                span.0,
                (state != "running").then_some(span.1),
                span.1 - span.0,
                sys::os_build().unwrap()
            ],
        )
        .unwrap();
        let ended = "UPDATE jobs SET state = ?2, last_attempt = 1 WHERE job_id = ?1";
        db.execute(ended, params![job.id, state]).unwrap();
        job.id
    }

    #[test]
    fn earlier_runs_of_a_kind_are_found_with_all_that_ran_meanwhile() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        let a = Some("a");
        let shown = Reader::open(&home(&dir)).unwrap();
        assert_eq!(shown.past("a").unwrap(), Past::default());
        past_run(&mut store, a, "succeeded", (100, 200));
        past_run(&mut store, a, "failed", (150, 180));
        let last = past_run(&mut store, a, "succeeded", (300, 450));
        past_run(&mut store, Some("b"), "cancelled", (440, 500));
        past_run(&mut store, None, "running", (445, 0));
        past_run(&mut store, a, "succeeded", (600, 610));
        // Nothing is known about how long this one took, only its memory.
        let old = past_run(&mut store, a, "succeeded", (700, 799));
        let forget = "UPDATE attempts SET os_build = 'older' WHERE job_id = ?1";
        store.db.execute(forget, [old]).unwrap();
        // About this one it is the other way round.
        let odd = past_run(&mut store, a, "succeeded", (800, 805));
        let miss = "UPDATE attempts SET partly_seen = 1 WHERE job_id = ?1";
        store.db.execute(miss, [odd]).unwrap();

        let past = shown.past("a").unwrap();
        assert_eq!(past.peaks_mb, [99, 10, 150, 100]);
        assert_eq!(past.at_least_mb, 5);
        let span = |from, to| Span { from, to };
        let other = |from, to, same_kind| Other {
            span: span(from, to),
            same_kind,
        };
        let open = other(445, i64::MAX, false);
        assert_eq!(
            past.runs,
            [
                (span(800, 805), vec![open]),
                (span(600, 610), vec![open]),
                (span(300, 450), vec![other(440, 500, false), open]),
                (span(100, 200), vec![other(150, 180, true)]),
            ]
        );
        let kinds = |most| -> Vec<_> {
            let jobs = shown.kinds(most).unwrap();
            jobs.into_iter().map(|j| (j.kind.unwrap(), j.id)).collect()
        };
        let all = [("a".to_owned(), odd), ("b".to_owned(), last + 1)];
        assert_eq!(kinds(9), all);
        assert_eq!(kinds(1), all[..1]);
    }

    #[test]
    fn the_ledger_does_not_grow_for_ever() {
        const DAY: i64 = 86_400_000;
        const A_DAY: i64 = 100;
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let mut store = SqliteStore::open(&home, false).unwrap();
        // Nothing here has to outlive a crash.
        store.db.execute_batch("PRAGMA synchronous = OFF").unwrap();
        let mut sizes = Vec::new();
        // Numbers as large as today's take more room than small ones.
        let first = 20_000;
        for day in first..first + 90 {
            for n in 0..A_DAY {
                let at = day * DAY + n * 60_000;
                let kind = ["a", "b", "c"].get(n as usize % 4).copied();
                let id = past_run(&mut store, kind, "succeeded", (at, at + 50_000));
                let ended = "UPDATE jobs SET updated_at = ?2 WHERE job_id = ?1";
                store.db.execute(ended, params![id, at + 50_000]).unwrap();
            }
            let before = (day + 1 - 30) * DAY;
            let mut old = store.ended().unwrap();
            old.retain(|(_, at)| *at < before);
            let old: Vec<JobId> = old.into_iter().map(|(id, _)| id).collect();
            store.forget(&old, before).unwrap();
            store
                .db
                .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
            sizes.push(fs::metadata(home.ledger()).unwrap().len());
        }
        let rows = |table: &str| -> i64 {
            let count = format!("SELECT count(*) FROM {table}");
            store.db.query_row(&count, [], |r| r.get(0)).unwrap()
        };
        assert_eq!((rows("jobs"), rows("attempts")), (30 * A_DAY, 30 * A_DAY));
        assert_eq!(rows("events"), 30 * A_DAY);
        // The first month fills it, and from then on every day is like the last.
        let (month, most) = (sizes[35], *sizes[36..].iter().max().unwrap());
        assert!(most <= month + month / 50, "{sizes:?}");
    }

    #[test]
    fn a_run_remembers_which_macos_it_ran_with() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        for (name, boot, expected) in [
            ("now", sys::boot_id().unwrap(), sys::os_build().ok()),
            ("before", "another".to_owned(), None),
        ] {
            let mut job = accept(&mut store, name);
            let attempt = Some(state::begin(&mut job, &boot, 0, 1).unwrap());
            store
                .save(
                    &Entry {
                        job: job.clone(),
                        attempt,
                    },
                    None,
                    1,
                )
                .unwrap();
            let found: Option<String> = store
                .db
                .query_row(
                    "SELECT os_build FROM attempts WHERE job_id = ?1",
                    [job.id],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(found, expected, "{name}");
        }
    }

    #[test]
    fn what_the_machine_was_like_is_kept_for_each_run() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        let mut entry = running(&mut store, "a", true);
        let id = entry.job.id;
        let shown = Reader::open(&home(&dir)).unwrap();
        assert_eq!(shown.load(id, 1).unwrap(), None);
        let load = RunLoad {
            incomplete: true,
            ..RunLoad::default()
        };
        store.save_load(id, 1, &load).unwrap();
        // Whoever saves the run later knows nothing about it.
        let run = entry.attempt.as_mut().unwrap();
        (run.peak_mb, run.partly_seen) = (5, true);
        store.save(&entry, None, 3).unwrap();
        assert_eq!(store.entry(id).unwrap(), Some(entry));
        assert_eq!(shown.load(id, 1).unwrap(), Some(load.clone()));
        assert_eq!(shown.load(id, 2).unwrap(), None);
        // The job may have been deleted meanwhile.
        store.save_load(77, 1, &load).unwrap();
    }

    /// A ledger as the version before shares has left it, with one job that
    /// waits and one that has a run.
    fn older(home: &Home) -> [JobId; 2] {
        let mut store = SqliteStore::open(home, false).unwrap();
        store.open_boot("one", 0, 0, &mut |_, _| {}).unwrap();
        let on_gpu = running(&mut store, "a", true).job.id;
        let mut waits = accept(&mut store, "b");
        waits.line.passed_over = 3;
        store.save_lines(&[(waits.id, waits.line)]).unwrap();
        store.record_clean_exit("one", 1).unwrap();
        drop(store);
        let db = Connection::open(home.ledger()).unwrap();
        db.execute_batch("DROP INDEX jobs_by_kind").unwrap();
        for (table, column, _) in ADDED {
            db.execute_batch(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
                .unwrap();
        }
        [on_gpu, waits.id]
    }

    #[test]
    fn an_older_ledger_is_copied_and_then_brought_up_to_date() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let [on_gpu, waits] = older(&home);
        let store = SqliteStore::open(&home, true).unwrap();
        let job = |id| store.entry(id).unwrap().unwrap().job;
        let half = Shares::from([("gpu".into(), 50)]);
        assert_eq!(
            (job(on_gpu).shares, job(waits).shares),
            (half, Shares::new())
        );
        assert_eq!(job(on_gpu).sent_shares, Shares::new());
        let line = job(waits).line;
        assert_eq!((line.passed_over, line.passed_by.len()), (3, 0));
        drop(store);
        // The copy is a whole ledger, and still an older one.
        let copy = home.ledger_before_upgrade();
        let mode = fs::metadata(&copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let db = Connection::open(&copy).unwrap();
        let all: u32 = db
            .query_row("SELECT count(*) FROM jobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(all, 2);
        assert!(db.prepare("SELECT shares FROM jobs").is_err());
        drop(db);
        // And that was it.
        let written = fs::metadata(&copy).unwrap().modified().unwrap();
        drop(SqliteStore::open(&home, true).unwrap());
        assert_eq!(fs::metadata(&copy).unwrap().modified().unwrap(), written);
    }

    #[test]
    fn without_a_copy_an_older_ledger_stays_as_it_is() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        older(&home);
        // Its name is taken by something that nobody can replace.
        fs::create_dir_all(home.ledger_before_upgrade().join("x")).unwrap();
        let opened = SqliteStore::open(&home, true);
        assert!(matches!(opened, Err(StoreError::CannotSave(_))));
        let db = Connection::open(home.ledger()).unwrap();
        assert!(db.prepare("SELECT shares FROM jobs").is_err());
        drop(db);
        fs::remove_dir_all(home.ledger_before_upgrade()).unwrap();
        // An unfinished copy of an earlier attempt is in nobody's way.
        let unfinished = home.ledger_before_upgrade().with_extension("db.new.0");
        fs::write(&unfinished, "half").unwrap();
        SqliteStore::open(&home, true).unwrap();
        assert!(!unfinished.exists() && home.ledger_before_upgrade().is_file());
    }

    /// The earlier version was put back for a while. It changes what it knows.
    #[test]
    fn who_has_passed_is_forgotten_if_an_earlier_version_has_begun_anew() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let mut store = SqliteStore::open(&home, false).unwrap();
        let mut job = accept(&mut store, "a");
        job.line.passed_over = 2;
        job.line.passed_by = BTreeSet::from([5, 6]);
        store.save_lines(&[(job.id, job.line.clone())]).unwrap();
        for (now, left) in [(4, 2), (1, 0)] {
            let db = Connection::open(home.ledger()).unwrap();
            db.execute("UPDATE jobs SET passed_over = ?1", [now])
                .unwrap();
            let line = store.entry(job.id).unwrap().unwrap().job.line;
            assert_eq!((line.passed_over, line.passed_by.len()), (now, left));
        }
    }

    #[test]
    fn a_first_start_that_was_cut_off_can_be_repeated() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let path = home.ledger();
        drop(SqliteStore::open(&home, false).unwrap());
        // Pages, but no tables: as if the power had gone in between.
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "PRAGMA foreign_keys = OFF;
             DROP TABLE events; DROP TABLE stops; DROP TABLE attempts; DROP TABLE jobs; DROP TABLE meta;",
        )
        .unwrap();
        drop(db);
        assert!(fs::metadata(&path).unwrap().len() > 0);
        assert!(matches!(
            SqliteStore::open(&home, true),
            Err(StoreError::Lost)
        ));
        SqliteStore::open(&home, false).unwrap();
    }

    #[test]
    fn a_clean_exit_counts_once_and_only_for_its_own_boot() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        let clean = |store: &mut SqliteStore, boot: &str| {
            let opened = store.open_boot(boot, 0, 0, &mut |_, _| {});
            opened.unwrap().0.clean_exit()
        };
        assert!(!clean(&mut store, "one"));
        store.record_clean_exit("one", 0).unwrap();
        assert!(clean(&mut store, "two"));
        assert!(!clean(&mut store, "three"), "it was cleared once read");
        // Shut down properly, started again, then the power went.
        store.record_clean_exit("three", 0).unwrap();
        assert!(clean(&mut store, "three"));
        assert!(!clean(&mut store, "four"));
    }

    /// A job of which run 1 is active, as the ledger has it.
    fn running(store: &mut SqliteStore, request_id: &str, uses_gpu: bool) -> Entry {
        let new = NewJob {
            uses_gpu,
            ..new_job(request_id)
        };
        let Submitted::New(mut job) = store.submit(&new, 1, Box::new(|_| Ok(()))).unwrap() else {
            panic!("known already")
        };
        let run = state::begin(&mut job, "one", 0, 2).unwrap();
        let entry = Entry {
            job,
            attempt: Some(run),
        };
        store.save(&entry, None, 2).unwrap();
        entry
    }

    #[test]
    fn a_restart_counts_the_gpu_jobs_and_everybody_waits_anew() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        store.open_boot("one", 0, 0, &mut |_, _| {}).unwrap();
        running(&mut store, "a", true);
        running(&mut store, "b", true);
        running(&mut store, "c", false);
        let mut waits = accept(&mut store, "d");
        waits.line = Line {
            number: 7,
            place: Some(3),
            since_ms: 900,
            passed_over: 2,
            passed_by: BTreeSet::from([1, 5]),
            mem_kept_ms: Some(950),
            shares_kept_ms: Some(960),
        };
        store.save_lines(&[(waits.id, waits.line.clone())]).unwrap();
        assert_eq!(store.last_numbers().unwrap(), (7, 3));
        assert_eq!(store.entry(waits.id).unwrap().unwrap().job, waits);

        // The scheduler starts again, the machine does not.
        let same = store.open_boot("one", 1_000, 1, &mut |_, _| {}).unwrap();
        assert_eq!((same.0.gpu_jobs, same.1), (0, Book::default()));
        assert_eq!(store.entry(waits.id).unwrap().unwrap().job, waits);

        let rules = crate::core::rules::Rules::for_machine(65_536, 1_000_000);
        let (previous, book) = store
            .open_boot("two", 5, 2, &mut |p, book| {
                book.on_start(p.gpu_jobs, "A", 2, &rules);
            })
            .unwrap();
        assert_eq!((previous.gpu_jobs, previous.clean_exit()), (2, false));
        let line = store.entry(waits.id).unwrap().unwrap().job.line;
        let expected = Line {
            number: 7,
            place: Some(3),
            since_ms: 5,
            passed_over: 2,
            passed_by: BTreeSet::from([1, 5]),
            ..Line::default()
        };
        assert_eq!(line, expected);
        // The crash was written down together with the new boot.
        let again = store.open_boot("two", 9, 3, &mut |_, _| {}).unwrap();
        assert_eq!(again.1, book);
        assert_ne!(book, Book::default());
    }

    #[test]
    fn a_crash_is_not_put_down_to_a_job_that_has_no_share_any_more() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        store.open_boot("one", 1, 1, &mut |_, _| {}).unwrap();
        running(&mut store, "a", true);
        for (request_id, let_go) in [("b", false), ("c", true)] {
            let mut entry = running(&mut store, request_id, true);
            entry.job.state = State::Succeeded;
            (entry.job.left_behind, entry.job.let_go) = (true, let_go);
            entry.attempt.as_mut().unwrap().phase = Phase::Ended;
            store.save(&entry, None, 3).unwrap();
            assert_eq!(store.entry(entry.job.id).unwrap(), Some(entry));
        }
        let (previous, _) = store.open_boot("two", 5, 2, &mut |_, _| {}).unwrap();
        assert_eq!(previous.gpu_jobs, 2);
        // An earlier version has run the last one again, which has left
        // something as well. That says nothing about this run.
        let again = "UPDATE jobs SET last_attempt = 2 WHERE job_id = 3";
        store.db.execute(again, []).unwrap();
        assert!(!store.entry(3).unwrap().unwrap().job.let_go);
        let (previous, _) = store.open_boot("three", 5, 3, &mut |_, _| {}).unwrap();
        assert_eq!(previous.gpu_jobs, 3);
        // Or it has seen that nothing is left.
        let gone = "UPDATE jobs SET last_attempt = 1, left_behind = 0 WHERE job_id = 3";
        store.db.execute(gone, []).unwrap();
        assert!(!store.entry(3).unwrap().unwrap().job.let_go);
    }

    #[test]
    fn alarms_and_their_history_are_kept() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        assert!(store.alarms().unwrap().is_empty());
        let alarm = Alarm {
            kind: "disk_low".into(),
            job: None,
            text: "3 GB left".into(),
            since: 12,
        };
        let alarms = [alarm];
        store
            .save_alarms(&alarms, &[(None, event()), (Some(4), event())], 12)
            .unwrap();
        assert_eq!(store.alarms().unwrap(), alarms);
        let lines: i64 = store
            .db
            .query_row("SELECT count(*) FROM events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(lines, 2);
    }

    #[test]
    fn finished_jobs_come_latest_first_and_all_are_counted() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        for (name, state, at) in [
            ("a", State::Failed, 30),
            ("b", State::Succeeded, 20),
            ("c", State::Failed, 40),
            ("d", State::Queued, 50),
        ] {
            let mut job = accept(&mut store, name);
            (job.state, job.updated_at) = (state, at);
            let entry = Entry { job, attempt: None };
            store.save(&entry, None, at).unwrap();
        }
        let names = |state, limit| -> Vec<String> {
            let found = store.finished(state, limit).unwrap();
            found.into_iter().map(|e| e.job.request_id).collect()
        };
        assert_eq!(names(None, 9), ["c", "a", "b"]);
        assert_eq!(names(None, 1), ["c"]);
        assert_eq!(names(Some(State::Succeeded), 9), ["b"]);
        assert_eq!(names(Some(State::Queued), 9), Vec::<String>::new());
        let mut totals = store.totals().unwrap();
        totals.sort();
        let expected = [
            (State::Queued, 1),
            (State::Succeeded, 1),
            (State::Failed, 2),
        ];
        assert_eq!(totals, expected);
    }

    #[test]
    fn what_makes_no_sense_or_is_missing_counts_as_damage() {
        for damage in [
            "UPDATE jobs SET state = 'asleep'",
            "UPDATE jobs SET command = 'no list'",
            "DELETE FROM meta",
            "ALTER TABLE jobs DROP COLUMN stop_mb",
            "DROP TABLE stops",
        ] {
            let dir = TempDir::new("ledger");
            let home = home(&dir);
            let mut store = SqliteStore::open(&home, false).unwrap();
            running(&mut store, "a", false);
            drop(store);
            let db = Connection::open(home.ledger()).unwrap();
            db.execute_batch(&format!("PRAGMA foreign_keys = OFF; {damage}"))
                .unwrap();
            drop(db);
            let opened = SqliteStore::open(&home, true).map(|_| ());
            assert!(
                matches!(opened, Err(StoreError::Broken(_))),
                "{damage}: {opened:?}"
            );
        }
    }

    #[test]
    fn whoever_writes_into_a_deleted_file_is_told() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let mut store = SqliteStore::open(&home, false).unwrap();
        accept(&mut store, "a");
        fs::remove_file(home.ledger()).unwrap();
        let written = store.record_clean_exit("one", 0);
        assert!(matches!(written, Err(StoreError::Broken(_))));
        assert!(matches!(
            SqliteStore::open(&home, true),
            Err(StoreError::Lost)
        ));
    }

    #[test]
    fn a_ledger_of_no_use_is_kept_with_what_belongs_to_it() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let names = || {
            let list = fs::read_dir(home.root()).unwrap();
            let mut names: Vec<_> = list
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        let wal = home.root().join("ledger.db-wal");
        fs::write(home.ledger(), "nonsense").unwrap();
        fs::write(&wal, "more").unwrap();
        fs::write(home.root().join("ledger.db-shm"), "").unwrap();
        let why = StoreError::Broken("so".into());
        let kept = SqliteStore::set_aside(&home, &why, 7).unwrap();
        assert_eq!(kept.unwrap(), home.root().join("ledger.broken-7.db"));
        assert_eq!(names(), ["ledger.broken-7.db", "ledger.broken-7.db-wal"]);

        // An empty one is nothing to look at, but what is left of one is.
        fs::write(home.ledger(), "").unwrap();
        fs::write(&wal, "").unwrap();
        let kept = SqliteStore::set_aside(&home, &StoreError::Lost, 8).unwrap();
        assert_eq!((kept, names().len()), (None, 2));
        fs::write(&wal, "the end of it").unwrap();
        let kept = SqliteStore::set_aside(&home, &StoreError::Lost, 9).unwrap();
        assert_eq!(kept.unwrap(), home.root().join("ledger.broken-9.db-wal"));
        assert!(!wal.exists());
        assert_eq!(SqliteStore::set_aside(&home, &why, 10).unwrap(), None);
    }

    #[test]
    fn only_what_has_ended_is_deleted_and_its_number_is_not_used_again() {
        let dir = TempDir::new("ledger");
        let mut store = SqliteStore::open(&home(&dir), false).unwrap();
        let at = |store: &mut SqliteStore, state, at| {
            let name = format!("job {at}");
            let mut entry = running(store, &name, false);
            entry.job.state = state;
            entry.job.updated_at = at;
            store.save(&entry, Some(&event()), at).unwrap();
            entry.job.id
        };
        let late = at(&mut store, State::Failed, 30);
        let early = at(&mut store, State::Succeeded, 10);
        let runs = at(&mut store, State::Running, 5);
        let left = at(&mut store, State::Cancelled, 6);
        let mut entry = store.entry(left).unwrap().unwrap();
        entry.job.left_behind = true;
        store.save(&entry, None, 6).unwrap();
        let old = [(None, event())];
        store.save_alarms(&[], &old, 3).unwrap();
        store.save_alarms(&[], &old, 20).unwrap();
        assert_eq!(store.ended().unwrap(), [(early, 10), (late, 30)]);

        store.forget(&[late, early, runs, left, 99], 15).unwrap();
        let there = |id| store.entry(id).unwrap().is_some();
        assert_eq!(
            [late, early, runs, left].map(there),
            [false, false, true, true]
        );
        let count = |what: &str| -> i64 {
            let query = format!("SELECT count(*) FROM {what}");
            store.db.query_row(&query, [], |r| r.get(0)).unwrap()
        };
        assert_eq!(count("attempts"), 2);
        assert_eq!(count("events WHERE job_id IS NULL"), 1);
        assert_eq!(
            count("events WHERE job_id NOT IN (SELECT job_id FROM jobs)"),
            0
        );
        store.forget(&[], 0).unwrap();
        assert!(accept(&mut store, "next").id > left);
    }

    #[test]
    fn what_passes_the_check_can_be_used() {
        let mut odd = Vec::new();
        for damage in [
            "UPDATE meta SET gpu_book = 'nonsense'",
            "UPDATE meta SET gpu_book = CAST(gpu_book AS BLOB)",
            "UPDATE meta SET alarms = CAST('[]' AS BLOB)",
            "UPDATE meta SET crashes = CAST('{}' AS BLOB)",
            "DROP TABLE events",
        ] {
            let dir = TempDir::new("ledger");
            let home = home(&dir);
            let mut store = SqliteStore::open(&home, false).unwrap();
            store.open_boot("one", 0, 0, &mut |_, _| {}).unwrap();
            running(&mut store, "a", false);
            drop(store);
            let db = Connection::open(home.ledger()).unwrap();
            db.execute_batch(&format!("PRAGMA foreign_keys = OFF; {damage}"))
                .unwrap();
            drop(db);
            // Either it is damaged and is put together again, or it works.
            let Ok(mut store) = SqliteStore::open(&home, true) else {
                continue;
            };
            let used = store
                .open_boot("one", 1, 1, &mut |_, _| {})
                .and_then(|_| store.crashes())
                .and_then(|_| store.alarms())
                .and_then(|_| store.save_alarms(&[], &[(None, event())], 2));
            if let Err(error) = used {
                odd.push(format!("{damage}: opened, and then: {error}"));
            }
        }
        assert!(odd.is_empty(), "{odd:#?}");
    }

    #[test]
    fn one_wrong_letter_does_not_let_a_request_in_twice() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let mut store = SqliteStore::open(&home, false).unwrap();
        let first = accept(&mut store, "request-of-monday");
        drop(store);
        // Once in the table, once in the index that finds it.
        let data = fs::read(home.ledger()).unwrap();
        let name = b"request-of-monday";
        let places: Vec<usize> = (0..data.len() - name.len())
            .filter(|&at| &data[at..at + name.len()] == name)
            .collect();
        assert_eq!(places.len(), 2);
        let mut twice = Vec::new();
        for at in places {
            let mut damaged = data.clone();
            damaged[at + name.len() - 1] ^= 1;
            fs::write(home.ledger(), damaged).unwrap();
            let Ok(mut store) = SqliteStore::open(&home, true) else {
                continue;
            };
            let again = store.submit(&new_job("request-of-monday"), 9, Box::new(|_| Ok(())));
            if let Ok(Submitted::New(job)) = again {
                twice.push(format!("byte {at}: job {} and job {}", first.id, job.id));
            }
        }
        assert!(twice.is_empty(), "{twice:?}");
    }

    /// The program has been replaced by a newer one, nothing else.
    #[test]
    fn a_healthy_ledger_from_before_the_mark_is_not_damaged() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let mut store = SqliteStore::open(&home, false).unwrap();
        accept(&mut store, "waits");
        drop(store);
        fs::remove_file(home.mark()).unwrap();
        // All that differs: the version before did not count its changes, and
        // called its format 1 as well.
        let db = Connection::open(home.ledger()).unwrap();
        db.execute_batch("ALTER TABLE meta DROP COLUMN writes")
            .unwrap();
        drop(db);
        let opened = SqliteStore::open(&home, true).map(|store| store.totals().unwrap());
        assert!(
            !matches!(opened, Err(StoreError::Broken(_))),
            "so everything that waits would be given up: {opened:?}"
        );
    }

    /// What a submission leaves in the folder of its job.
    fn accept_with_files(store: &mut SqliteStore, home: &Home, request_id: &str) -> JobId {
        let jobs = home.clone();
        let write = Box::new(move |id| {
            let dir = jobs.job(id);
            fs::create_dir_all(dir.root())?;
            fs::write(dir.spec(), format!("{{\"job\": {id}}}"))?;
            fs::write(dir.env(), "{}")
        });
        match store.submit(&new_job(request_id), 1, write).unwrap() {
            Submitted::New(job) => job.id,
            Submitted::Known(job) => panic!("known already: {job:?}"),
        }
    }

    fn copy_ledger(from: &Home, to: &Home) {
        fs::copy(from.ledger(), to.ledger()).unwrap();
        fs::copy(from.mark(), to.mark()).unwrap();
        for ending in ["db-wal", "db-shm"] {
            let _ = fs::remove_file(to.ledger().with_extension(ending));
        }
    }

    /// A copy from yesterday is put back. Three jobs have been accepted since,
    /// and all of them still wait. A submission that was cut off leaves one
    /// folder at most.
    #[test]
    fn jobs_that_wait_do_not_vanish_with_an_old_copy() {
        let (dir, backup) = (TempDir::new("ledger"), TempDir::new("backup"));
        let (home, backup) = (home(&dir), home(&backup));
        let mut store = SqliteStore::open(&home, false).unwrap();
        accept_with_files(&mut store, &home, "yesterday");
        drop(store);
        copy_ledger(&home, &backup);
        let mut store = SqliteStore::open(&home, true).unwrap();
        let since: Vec<JobId> = ["one", "two", "three"]
            .iter()
            .map(|request| accept_with_files(&mut store, &home, request))
            .collect();
        drop(store);
        copy_ledger(&backup, &home);
        let Ok(mut store) = SqliteStore::open(&home, true) else {
            return; // It is put together again, and says so.
        };
        let known: Vec<bool> = since
            .iter()
            .map(|&job| store.entry(job).unwrap().is_some())
            .collect();
        let next = accept_with_files(&mut store, &home, "today");
        panic!("taken for healthy; jobs {since:?} are known: {known:?}; the next job is {next}");
    }

    /// The same, but job 1 had failed before the copy was made. Then somebody
    /// has retried it, and run 2 is still going on.
    #[test]
    fn a_later_run_of_a_job_that_had_ended_is_noticed_with_an_old_copy() {
        let (dir, backup) = (TempDir::new("ledger"), TempDir::new("backup"));
        let (home, backup) = (home(&dir), home(&backup));
        let mut store = SqliteStore::open(&home, false).unwrap();
        let id = accept_with_files(&mut store, &home, "yesterday");
        let mut entry = store.entry(id).unwrap().unwrap();
        let mut run = state::begin(&mut entry.job, "boot", 0, 1).unwrap();
        run.phase = Phase::Ended;
        (entry.job.state, entry.attempt) = (State::Failed, Some(run));
        store.save(&entry, None, 2).unwrap();
        fs::write(home.job(id).start(1), "{}").unwrap();
        drop(store);
        copy_ledger(&home, &backup);
        // Run 2, as its supervisor leaves it.
        fs::write(home.job(id).current(), "2\n").unwrap();
        fs::write(home.job(id).start(2), "{}").unwrap();
        fs::write(home.job(id).log(2), "going on").unwrap();
        copy_ledger(&backup, &home);
        let opened = SqliteStore::open(&home, true);
        let job = opened.map(|store| store.entry(id).unwrap().unwrap().job);
        assert!(
            job.is_err(),
            "taken for healthy, and nobody looks after run 2: {job:?}"
        );
    }

    /// `rebuild` says that a folder that somebody has copied is not another
    /// job. The ledger is healthy, and one job waits.
    #[test]
    fn a_folder_that_somebody_has_copied_does_not_damage_the_ledger() {
        let dir = TempDir::new("ledger");
        let home = home(&dir);
        let mut store = SqliteStore::open(&home, false).unwrap();
        let first = accept_with_files(&mut store, &home, "ran");
        accept_with_files(&mut store, &home, "waits");
        drop(store);
        fs::write(home.job(first).current(), "1\n").unwrap();
        fs::create_dir(home.job(100).root()).unwrap();
        for item in fs::read_dir(home.job(first).root()).unwrap() {
            let item = item.unwrap();
            fs::copy(item.path(), home.job(100).root().join(item.file_name())).unwrap();
        }
        let opened = SqliteStore::open(&home, true).map(|_| ());
        assert!(opened.is_ok(), "all that waits is given up: {opened:?}");
    }
}
