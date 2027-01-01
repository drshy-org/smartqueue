//! The supervisor: one per run, in a session of its own.
//!
//! It starts the command only while holding the job's lock and only if this
//! run is still the current one, and it leaves only after the result is safely
//! on disk. The lock is passed on to the command, so it stays held for as long
//! as anything of the job is alive, even if the supervisor is killed.

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::asking::{Act, Asked, Terms};
use crate::core::model::{Ending, JobId};
use crate::core::reconcile::Paper;
use crate::files::{Environment, RefusedFile, ResultFile, Spec, StopFile, exit};
use crate::mac::clock::SystemClock;
use crate::mac::exec::SUPERVISOR_SIGNALS;
use crate::mac::proc::{self, Markers, Roster, marker_value};
use crate::mac::signal::{self, Outcome};
use crate::mac::spawn::{Place, Spawn, find_program, is_crowded, spawn};
use crate::mac::{disk, lock, sys};
use crate::name::JOB_ENV;
use crate::paths::{Home, JobDir};
use crate::ports::{Clock, Ident, StartPaper};

/// Enough for any result file, taken before the command starts.
const RESULT_BYTES: usize = 4096;
/// Someone who has just let go of the lock may need a moment to leave.
const LOCK_PATIENCE_MS: u64 = 5_000;
const DEFAULT_GRACE_SECS: u32 = 10;

/// How often to see whether the log has become too long.
const LOG_PAUSE: Duration = Duration::from_secs(1);
/// How long to try again if macOS has no room for another process.
const PATIENCE_IF_CROWDED: Duration = Duration::from_secs(60);

/// `log_max_mb`: how much of the output is kept. `None` means all of it.
pub fn run(home: &Home, job: JobId, n: u32, log_max_mb: Option<u64>) -> i32 {
    sys::block_signals(&SUPERVISOR_SIGNALS);
    match prepare(home, job, n, log_max_mb) {
        Ok(ready) => ready.supervise(),
        Err(code) => code,
    }
}

struct Supervisor {
    home: Home,
    dir: JobDir,
    job: JobId,
    n: u32,
    signals: Signals,
    roster: Roster,
    markers: Markers,
    /// Held until this process exits.
    lock: File,
    log: File,
    log_max: Option<u64>,
    child: Option<i32>,
    /// The command is on its way out and no event will announce it.
    exiting: bool,
}

fn prepare(home: &Home, job: JobId, n: u32, log_max_mb: Option<u64>) -> Result<Supervisor, i32> {
    let dir = home.job(job);
    let signals = Signals::new().map_err(|_| exit::SETUP)?;
    // SAFETY: no arguments. Normally we already lead our own session.
    unsafe {
        if libc::getsid(0) != libc::getpid() && libc::setsid() < 0 {
            return Err(exit::SETUP);
        }
    }

    let lock_file = lock::open(&dir.lock()).map_err(|e| disk_or(&e, exit::SETUP))?;
    let clock = SystemClock;
    let give_up = clock.elapsed_ms() + LOCK_PATIENCE_MS;
    while !lock::try_lock(&lock_file).map_err(|_| exit::SETUP)? {
        if clock.elapsed_ms() >= give_up {
            return Err(refuse(&dir, n, "another copy of this job holds the lock"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Only now: whoever withdraws this run changes `current` first and looks
    // at the lock second, so one of us always notices the other.
    let current = std::fs::read_to_string(dir.current()).unwrap_or_default();
    if current.trim() != n.to_string() {
        return Err(refuse(&dir, n, "this run has been withdrawn"));
    }
    if dir.start(n).exists() {
        return Err(refuse(&dir, n, "this run was already started once"));
    }
    if signals.stop_pending() {
        return Err(refuse(&dir, n, "asked to stop before the start"));
    }

    // Take everything the ending will need while nothing has started yet.
    disk::reserve(&dir.result_tmp(n), RESULT_BYTES).map_err(|_| exit::DISK)?;
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(dir.log(n))
        .map_err(|_| exit::DISK)?;
    let own = proc::find(std::process::id() as i32)
        .ok_or(exit::SETUP)?
        .ident;
    let coalition = proc::coalition(own.pid);
    let boot_id = sys::boot_id().map_err(|_| exit::SETUP)?;
    let paper = StartPaper {
        supervisor: own.clone(),
        coalition,
        boot_id: boot_id.clone(),
        started_at: clock.wall_ms(),
    };
    let paper = disk::to_sealed_json(&paper).map_err(|_| exit::SETUP)?;
    match disk::create_once(&dir.start(n), &paper) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(refuse(&dir, n, "this run was already started once"));
        }
        Err(_) => return Err(exit::DISK),
    }

    // From here on the run counts as started and must end with a result.
    let spec = read_patiently::<Spec>(&dir.spec());
    let env = read_patiently::<Environment>(&dir.env());
    let marker = match &spec {
        Paper::Read(spec) => marker_value(&spec.ledger_id, job, n),
        _ => String::new(),
    };
    let mut supervisor = Supervisor {
        home: home.clone(),
        dir,
        job,
        n,
        signals,
        roster: Roster::new(n, &boot_id, marker.clone()).supervised_by(own, coalition),
        markers: Markers::default(),
        lock: lock_file,
        log,
        log_max: log_max_mb.map(|mb| mb << 20),
        child: None,
        exiting: false,
    };
    let (Paper::Read(spec), Paper::Read(env)) = (spec, env) else {
        return Err(supervisor.finish(Ending::NotStarted {
            why: "its files are missing or damaged, submit it again".into(),
        }));
    };
    if supervisor.signals.stop_pending() {
        return Err(supervisor.finish(Ending::StoppedBeforeStart));
    }
    let begun = Instant::now();
    let started = loop {
        let env = env.clone();
        let started = start_command(
            &spec,
            env,
            marker.clone(),
            &supervisor.log,
            &supervisor.lock,
        );
        match &started {
            // That has nothing to do with the command, and may pass.
            Err(error) if is_crowded(error) && begun.elapsed() < PATIENCE_IF_CROWDED => {
                std::thread::sleep(Duration::from_secs(1));
                if supervisor.signals.stop_pending() {
                    return Err(supervisor.finish(Ending::StoppedBeforeStart));
                }
            }
            _ => break started,
        }
    };
    match started {
        Ok(pid) => {
            supervisor.remember_main(pid);
            supervisor.exiting = !supervisor.signals.watch_exit(pid);
            supervisor.child = Some(pid);
            Ok(supervisor)
        }
        Err(error) => {
            let why = error.to_string();
            Err(supervisor.finish(if is_crowded(&error) {
                Ending::NoRoom { why }
            } else {
                Ending::NotStarted { why }
            }))
        }
    }
}

/// A file that cannot be read right now may be readable in a moment.
fn read_patiently<T: serde::de::DeserializeOwned>(path: &Path) -> Paper<T> {
    for _ in 0..20 {
        if let Ok(paper) = disk::read_json(path) {
            return paper;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Paper::Unreadable
}

fn disk_or(error: &io::Error, other: i32) -> i32 {
    if disk::is_full(error) {
        exit::DISK
    } else {
        other
    }
}

fn refuse(dir: &JobDir, n: u32, why: &str) -> i32 {
    let saved = disk::to_json(&RefusedFile { why: why.into() })
        .and_then(|data| disk::replace(&dir.refused(n), &data));
    match saved {
        Ok(()) => exit::REFUSED,
        Err(error) => disk_or(&error, exit::REFUSED),
    }
}

fn start_command(
    spec: &Spec,
    env: Environment,
    marker: String,
    log: &File,
    lock_file: &File,
) -> io::Result<i32> {
    let cwd = Path::new(&spec.cwd);
    if !cwd.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("no such folder: {}", spec.cwd),
        ));
    }
    let args: Vec<OsString> = spec.command.iter().map(OsString::from).collect();
    let first = args
        .first()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "the command is empty"))?;
    let program = find_program(first, cwd, env.get("PATH").map(OsStr::new))?;
    let env: Vec<(OsString, OsString)> = env
        .into_iter()
        .filter(|(key, _)| key != JOB_ENV)
        .chain(std::iter::once((JOB_ENV.to_owned(), marker)))
        .map(|(key, value)| (key.into(), value.into()))
        .collect();
    spawn(&Spawn {
        program: &program,
        args: &args,
        env: &env,
        cwd,
        place: Place::OwnGroup,
        blocked: &[],
        output: Some(log.as_raw_fd()),
        keep: &[lock_file.as_raw_fd()],
    })
}

struct Stopping {
    terms: Terms,
    /// The scheduler asked for it. Otherwise it is somebody else, most likely
    /// macOS shutting down and asking the command at the same time.
    ordered: bool,
    /// The command, or something of it, has been sent a signal.
    reached: bool,
}

impl Stopping {
    /// Did it end because of us? If it was faster, its own result counts.
    fn caused(&self, status: i32) -> bool {
        let by_signal = libc::WIFSIGNALED(status)
            && matches!(libc::WTERMSIG(status), libc::SIGTERM | libc::SIGKILL);
        !self.ordered || self.reached || by_signal
    }
}

impl Supervisor {
    /// Even if the command ends at once, its children can be told by it.
    fn remember_main(&mut self, pid: i32) {
        let Some(main) = proc::find_own_child(pid) else {
            return;
        };
        // Best effort: without the file there are other ways to find them.
        let _ = disk::to_sealed_json(&main)
            .and_then(|data| disk::replace(&self.dir.main(self.n), &data));
        self.roster.set_main(main);
    }

    fn supervise(mut self) -> i32 {
        let mut stopping: Option<Stopping> = None;
        let mut asked = Asked::default();
        let mut ended = false;
        loop {
            // First of all, has the command ended? If it was gone before we
            // noticed a request to stop, its own result counts.
            if !ended && let Some(status) = self.collect(self.exiting) {
                let stopped = stopping.as_ref().is_some_and(|s| s.caused(status));
                self.save(ending(status, stopped));
                ended = true;
            }
            if self.signals.take_stop() {
                if ended && stopping.is_none() {
                    // It ended by itself; what is left is not ours to judge.
                    return exit::DONE;
                }
                stopping = Some(self.read_order(stopping.take()));
            }
            let Some(order) = &mut stopping else {
                if ended {
                    return exit::DONE;
                }
                let woken = self.signals.wait(self.log_max.map(|_| LOG_PAUSE));
                self.shorten_log();
                if woken == Woken::ChildExited
                    && let Some(status) = self.collect(true)
                {
                    self.save(ending(status, false));
                    ended = true;
                }
                continue;
            };

            // Not being able to look does not mean that nobody is left.
            let looked = if self.roster.is_stopping() {
                self.roster.look_now(&mut self.markers)
            } else {
                // The scheduler has been watching all along, we have not. But
                // from now on it may take what we do for something else.
                if let Ok(Paper::Read(list)) = disk::read_sealed_json(&self.dir.procs()) {
                    self.roster.learn(&list);
                }
                self.roster.look_before_stopping(&mut self.markers)
            };
            if looked.is_err() {
                self.signals.wait(Some(Duration::from_millis(200)));
                continue;
            }
            // Those that we have to spare are the scheduler's concern.
            let left = self.roster.living();
            if left.is_empty() && ended {
                return exit::DONE;
            }
            let now_ms = SystemClock.awake_ms();
            let creators = self.roster.creators();
            for (who, act) in asked.next(&left, &creators, order.terms, now_ms) {
                // The command comes first. If it has just ended by itself, its
                // own result counts, whatever happens to its children next.
                if !ended
                    && !order.reached
                    && let Some(status) = self.collect(false)
                {
                    self.save(ending(status, order.caused(status)));
                    ended = true;
                }
                let sent = self.signal(&who, act);
                asked.done(&who, act, sent, now_ms);
                order.reached |= sent;
            }
            self.shorten_log();
            let late = order.terms.force && now_ms >= order.terms.deadline_ms;
            let pause = if late { 50 } else { 200 };
            self.signals.wait(Some(Duration::from_millis(pause)));
        }
    }

    fn signal(&self, who: &Ident, act: Act) -> bool {
        let signal = match act {
            Act::Ask => libc::SIGTERM,
            Act::Kill => libc::SIGKILL,
        };
        let why = format!("job {}, run {}", self.job, self.n);
        let log = self.home.signal_log();
        signal::send(&self.roster.ours(), who, signal, &why, &log) == Outcome::Sent
    }

    /// A command that writes without end must not fill the disk.
    fn shorten_log(&self) {
        if let Some(most) = self.log_max {
            // Tried again in a second.
            let _ = disk::keep_end(&self.log, most);
        }
    }

    /// The terms of a stop. A second request can only make them stricter.
    fn read_order(&self, before: Option<Stopping>) -> Stopping {
        let file = disk::read_json::<StopFile>(&self.dir.stop(self.n));
        let ordered = matches!(file, Ok(Paper::Read(_)));
        let file = match file {
            Ok(Paper::Read(file)) => file,
            // Nobody says that it may be killed. If it should be, the scheduler
            // knows, and does that itself when we take too long.
            _ => StopFile {
                grace_secs: DEFAULT_GRACE_SECS,
                force: false,
            },
        };
        let grace_ms = u64::from(file.grace_secs) * 1000;
        let terms = Terms {
            deadline_ms: SystemClock.awake_ms() + grace_ms,
            grace_ms,
            force: file.force,
        };
        match before {
            Some(old) => Stopping {
                terms: Terms {
                    deadline_ms: old.terms.deadline_ms.min(terms.deadline_ms),
                    grace_ms: old.terms.grace_ms.min(grace_ms),
                    force: old.terms.force || file.force,
                },
                ordered: old.ordered && ordered,
                reached: old.reached,
            },
            None => Stopping {
                terms,
                ordered,
                reached: false,
            },
        }
    }

    fn collect(&mut self, block: bool) -> Option<i32> {
        let pid = self.child?;
        let mut status = 0;
        let flags = if block { 0 } else { libc::WNOHANG };
        loop {
            // SAFETY: our own child, not collected yet.
            let got = unsafe { libc::waitpid(pid, &raw mut status, flags) };
            if got == pid {
                self.child = None;
                return Some(status);
            }
            if got == 0 {
                return None;
            }
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                self.child = None;
                return None;
            }
        }
    }

    fn finish(&self, ending: Ending) -> i32 {
        self.save(ending);
        exit::DONE
    }

    /// Does not return before the result is safely stored. While the disk is
    /// full we keep the lock and try again every second.
    fn save(&self, ending: Ending) {
        let file = ResultFile {
            ending,
            ended_at: SystemClock.wall_ms(),
        };
        let Ok(data) = disk::to_json(&file) else {
            return;
        };
        let (tmp, path) = (self.dir.result_tmp(self.n), self.dir.result(self.n));
        while disk::finish(&tmp, &path, &data).is_err() {
            if !self.dir.root().is_dir() {
                return; // The whole job folder is gone; nobody will ever read it.
            }
            // Whatever the command has left behind may go on writing.
            self.shorten_log();
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

fn ending(status: i32, after_stop: bool) -> Ending {
    if libc::WIFSIGNALED(status) {
        Ending::Signalled {
            signal: libc::WTERMSIG(status),
            after_stop,
        }
    } else {
        Ending::Exited {
            code: libc::WEXITSTATUS(status),
            after_stop,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Woken {
    ChildExited,
    Other,
}

/// Waits for "stop" and "the command has ended" without polling.
struct Signals {
    queue: OwnedFd,
    stop: std::cell::Cell<bool>,
}

impl Signals {
    fn new() -> io::Result<Self> {
        // SAFETY: a new descriptor that only `queue` owns.
        let queue = unsafe {
            let fd = libc::kqueue();
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        let signals = Signals {
            queue,
            stop: false.into(),
        };
        for signal in SUPERVISOR_SIGNALS {
            signals.add(signal as usize, libc::EVFILT_SIGNAL, 0)?;
        }
        // The queue reports only signals that arrive from now on. Earlier ones
        // are waiting, because they were blocked when we were started.
        // SAFETY: plain set, filled in by the call.
        unsafe {
            let mut waiting: libc::sigset_t = std::mem::zeroed();
            libc::sigpending(&raw mut waiting);
            if SUPERVISOR_SIGNALS
                .iter()
                .any(|&s| libc::sigismember(&raw const waiting, s) == 1)
            {
                signals.stop.set(true);
            }
        }
        Ok(signals)
    }

    fn add(&self, ident: usize, filter: i16, fflags: u32) -> io::Result<()> {
        let event = libc::kevent {
            ident,
            filter,
            flags: libc::EV_ADD,
            fflags,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: one valid change, no events wanted.
        let rc = unsafe {
            libc::kevent(
                self.queue.as_raw_fd(),
                &raw const event,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Returns false if the command is ending already: then there will be no
    /// event, but waiting for it returns at once.
    fn watch_exit(&self, pid: i32) -> bool {
        self.add(pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT)
            .is_ok()
    }

    fn wait(&self, limit: Option<Duration>) -> Woken {
        let limit = limit.map(|d| libc::timespec {
            tv_sec: d.as_secs() as libc::time_t,
            tv_nsec: libc::c_long::from(d.subsec_nanos() as i32),
        });
        // SAFETY: one event is written at most; the time limit may be null.
        unsafe {
            let mut event: libc::kevent = std::mem::zeroed();
            let got = libc::kevent(
                self.queue.as_raw_fd(),
                std::ptr::null(),
                0,
                &raw mut event,
                1,
                limit.as_ref().map_or(std::ptr::null(), |l| &raw const *l),
            );
            if got <= 0 {
                return Woken::Other;
            }
            if event.filter == libc::EVFILT_PROC {
                return Woken::ChildExited;
            }
            self.stop.set(true);
            Woken::Other
        }
    }

    /// Also picks up signals that nobody has waited for yet.
    fn stop_pending(&self) -> bool {
        self.wait(Some(Duration::ZERO));
        self.stop.get()
    }

    fn take_stop(&self) -> bool {
        self.stop.take()
    }
}
