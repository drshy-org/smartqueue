//! The background program. One thread decides and writes the ledger; the
//! others only wait for something and tell it.

use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::clean::{self, Wanted};
use crate::config::{self, Machine};
use crate::core::model::{Attempt, JobId, Line};
use crate::core::rules::Rules;
use crate::files::Spec;
use crate::folder;
use crate::load::Loads;
use crate::logbook;
use crate::mac::awake::Awake;
use crate::mac::clock::SystemClock;
use crate::mac::exec::MacExecutor;
use crate::mac::others::{Outside, biggest_outside};
use crate::mac::proc::{MacProcesses, Markers, Rosters};
use crate::mac::{disk, gpu, lock, open, proc, sys};
use crate::name::{NAME, VERSION};
use crate::paths::Home;
use crate::patient::{EndTogether, Patient};
use crate::ports::{Alarm, Clock, LeftAlone, MemoryReader, NewJob, Store, StoreError};
use crate::proto::{
    AdviceReply, DoneReply, Envelope, ErrorReply, JobReply, ListReply, LoadReply, MAX_REQUEST,
    MachineReply, Reply, Request, Submit,
};
use crate::rebuild::{Present, rebuild};
use crate::sched::{Parts, Refusal, Retry, Scheduler, View, WriteJob};
use crate::settings;
use crate::shown::Shown;
use crate::spare::Spare;
use crate::sqlite::{SqliteStore, note_damage};
use crate::watchdog::{self, Rounds};

const OPEN_FILES: u64 = 8192;
/// Longest path that fits into the address of a local socket.
const MAX_SOCKET_PATH: usize = 103;

/// So many programs outside of the queue are named, and so long an answer is
/// used again, because asking is not cheap.
const OUTSIDE: usize = 3;
const OUTSIDE_MS: u64 = 5_000;

/// Whoever has not taken its answer by then does not get the rest.
const SEND_LIMIT: Duration = Duration::from_secs(30);

/// How busy the machine was during so many runs is remembered until the ledger
/// can take it.
const MOST_UNSAVED: usize = 100;

type Mac<M> = Scheduler<MacExecutor, MacProcesses, Patient<SqliteStore>, SystemClock, M>;

enum Message {
    Ask(Request, UnixStream, u64),
    /// The client of this connection has gone away.
    Gone(u64),
    /// How much memory macOS lets the GPU use, if it says so.
    GpuLimit(Option<u64>),
    /// It is time to look for what can be deleted.
    Tidy,
    /// That has been done.
    Tidied(clean::Done),
    /// A child has exited: look now instead of at the next full second.
    Look,
    Quit,
}

macro_rules! say {
    ($($part:tt)*) => { logbook::line(&format!($($part)*)) };
}

/// `service`: launchd has started us, so we have a group of our own.
/// `memory` is what tells how much there is; tests pretend another machine.
pub fn run(home: &Home, program: PathBuf, service: bool, memory: impl MemoryReader) -> i32 {
    let code = match serve(home, program, service, memory) {
        Ok(()) => 0,
        Err(error) => {
            say!("stopping: {error}");
            1
        }
    };
    logbook::finish();
    code
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn serve(
    home: &Home,
    program: PathBuf,
    service: bool,
    memory: impl MemoryReader,
) -> Result<(), String> {
    // Every thread started from here on inherits this, so exactly one thread,
    // the one that waits for them, gets to see these signals.
    let signals = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGCHLD];
    sys::keep_child_signals();
    sys::block_signals(&signals);

    if let Err(why) = folder::claim(home) {
        // Nobody sees what goes to the terminal of launchd, and this is the
        // file in which everybody looks.
        if service && home.own_log().is_file() {
            logbook::open(home.own_log(), false).map_err(text)?;
        }
        return Err(why);
    }
    // launchd would keep what we say in one file that only grows.
    logbook::open(home.own_log(), !service).map_err(text)?;
    if home.socket().as_os_str().len() > MAX_SOCKET_PATH {
        return Err(format!(
            "the path of the folder is too long for a socket: {}",
            home.root().display()
        ));
    }

    let (tell, inbox) = channel();
    let quit = Arc::new(AtomicBool::new(false));
    {
        let (tell, quit) = (tell.clone(), quit.clone());
        spawn_for_good("signals", move || wait_for_signals(&signals, &tell, &quit))?;
    }

    // Held until this process ends, and never passed on.
    let scheduler_lock = lock::open(&home.scheduler_lock()).map_err(text)?;
    let mut announced = false;
    while !lock::try_lock(&scheduler_lock).map_err(text)? {
        if quit.load(Ordering::SeqCst) {
            return Ok(());
        }
        if !std::mem::replace(&mut announced, true) {
            say!("another scheduler is running, waiting for it to end");
        }
        thread::sleep(Duration::from_millis(200));
    }
    let files = sys::raise_open_files(OPEN_FILES).map_err(text)?;
    let boot_id = sys::boot_id().map_err(text)?;

    let jobs_exist = folder::holds_jobs(home).map_err(text)?;
    let mut machine = Machine {
        total_mb: memory.read().map_err(text)?.total >> 20,
        disk_mb: disk::space(home.root()).map_err(text)?.total_mb,
        gpu_limit_mb: None,
    };
    let is_new = !jobs_exist && !home.ledger().exists();
    let settings::InUse { rules, keys, fault } = settings::at_start(home, &machine, is_new);
    if let Some(fault) = &fault {
        say!("configuration: {}", fault.text);
    }

    // Answer the phone as soon as possible, but say that we are not ready yet.
    let excuse: Excuse = Arc::new(Mutex::new(Some(ErrorReply::starting())));
    let mut said = false;
    let socket = loop {
        let error = match open_socket(home) {
            Ok(socket) => break socket,
            Err(error) if error.kind() == io::ErrorKind::StorageFull => error,
            Err(other) => return Err(text(other)),
        };
        // Ending would not help here either.
        if !std::mem::replace(&mut said, true) {
            say!("nobody can ask for anything, because there is no room for a socket: {error}");
        }
        make_room(home, &rules);
        if is_told_to_quit(&inbox, Some(SystemClock.elapsed_ms() + 5_000)) {
            return Ok(());
        }
    };
    {
        let (tell, excuse) = (tell.clone(), excuse.clone());
        spawn_for_good("socket", move || accept(&socket, &tell, &excuse))?;
    }

    let os_build = sys::os_build().map_err(text)?;
    let present = Present {
        boot_id: &boot_id,
        os_build: &os_build,
        rules: &rules,
    };
    let mut said = None;
    let store = loop {
        let error = match open_ledger(home, jobs_exist, &present) {
            Ok(store) => break store,
            Err(error) => error,
        };
        // Ending would not help: launchd would start us again and again, and
        // nobody would hear why.
        let news = error.to_string();
        if said.as_ref() != Some(&news) {
            say!("doing nothing: {news}");
            said = Some(news);
        }
        let is_final = matches!(error, StoreError::TooNew(_));
        set(
            &excuse,
            Some(if is_final {
                ErrorReply::too_old(&error)
            } else {
                ErrorReply::no_ledger(&error)
            }),
        );
        if !is_final {
            make_room(home, &rules);
        }
        let until = SystemClock.elapsed_ms() + 5_000;
        if is_told_to_quit(&inbox, (!is_final).then_some(until)) {
            let _ = fs::remove_file(home.socket());
            return Ok(());
        }
    };
    if said.is_some() {
        say!("the ledger can be used again");
        set(&excuse, Some(ErrorReply::starting()));
    }
    // There is nothing to look after yet, so wait even for a very slow disk.
    let store = Patient::new(store, Duration::from_secs(300)).map_err(text)?;
    let ledger_id = store.ledger_id().to_owned();
    let own = proc::find(std::process::id() as i32).filter(|p| service && p.parent <= 1);
    let rosters = Arc::new(Rosters::new(own.map(|p| p.ident.unique)));
    {
        let (home, rosters, program) = (home.clone(), rosters.clone(), program.clone());
        spawn_for_good("processes", move || {
            follow_processes(&home, &rosters, &program);
        })?;
    }
    {
        let (program, tell) = (program.clone(), tell.clone());
        spawn("gpu", move || ask_for_gpu_limit(&program, &tell))?;
    }
    let own_program = program.clone();
    let parts = Parts {
        exec: MacExecutor::new(home.clone(), program),
        procs: MacProcesses::new(home.clone(), &ledger_id, &boot_id, rosters.clone()),
        store,
        clock: SystemClock,
        memory,
    };
    let mut scheduler = Scheduler::new(parts, &boot_id, &os_build, rules).map_err(|error| {
        if let StoreError::Broken(why) = &error {
            note_damage(home, why);
        }
        text(error)
    })?;
    scheduler.survives_faults = true;
    scheduler.set_config_fault(fault);

    say!(
        "{NAME} {VERSION} started, process {}, up to {files} open files",
        std::process::id()
    );
    let loads = Arc::new(Loads::default());
    {
        let (program, loads) = (own_program, loads.clone());
        // Without it all goes on, only nobody knows how busy the machine is.
        if let Err(error) = spawn("load", move || loads.keep_reading(&program)) {
            say!("warning: how busy the machine is cannot be read: {error}");
        }
    }
    let mut desk = Desk {
        home: home.clone(),
        rosters,
        loads,
        shown: Shown::new(home).map_err(text)?,
        outside: Arc::default(),
        waiting: BTreeMap::new(),
        wanted: Wanted::default(),
        keys,
    };
    desk.loads.were_there(scheduler.begun());
    let _ = desk.loads.follow(scheduler.running());
    let mut unsaved = VecDeque::new();
    let mut awake = StayAwake::default();
    let mut pace = scheduler.tick();
    // Only from here on: a long ledger may take its time.
    let rounds = Rounds::default();
    rounds.begin();
    watchdog::watch(rounds.clone()).map_err(text)?;
    let limits = Arc::new(Limits::default());
    limits.set(scheduler.rules());
    let (order, orders) = channel();
    {
        let house = House {
            home: home.clone(),
            limits: limits.clone(),
            wanted: desk.wanted.clone(),
        };
        spawn_for_good("house", move || house.keep(&tell, &orders))?;
    }
    set(&excuse, None);
    let mut trouble: Option<String> = None;
    let mut announced = HashSet::new();
    let mut alarms = Vec::new();
    loop {
        announced = announce(&scheduler.left_alone().collect::<Vec<_>>(), &announced);
        unsaved.extend(desk.loads.follow(scheduler.running()));
        while let Some(((job, n), load)) = unsaved.front()
            && scheduler.save_load(*job, *n, load).is_ok()
        {
            unsaved.pop_front();
        }
        // The ledger may be busy for a while, but nobody needs these so much.
        while unsaved.len() > MOST_UNSAVED {
            unsaved.pop_front();
        }
        desk.answer_finished(&scheduler);
        awake.while_busy(scheduler.is_busy());
        if scheduler.trouble() != trouble.as_deref() {
            trouble = scheduler.trouble().map(str::to_owned);
            say!("trouble: {}", trouble.as_deref().unwrap_or("over"));
        }
        log_alarms(scheduler.alarms(), &mut alarms);
        if let Some(why) = scheduler.is_broken() {
            // launchd starts us again, and then it is repaired.
            note_damage(home, &why);
            return Err(format!("the ledger is damaged: {why}"));
        }
        limits.set(scheduler.rules());
        limits.written(home, scheduler.take_ended());
        rounds.rest();
        let message = next(&inbox, scheduler.rest_ms(pace), desk.next_deadline());
        rounds.begin();
        match message {
            Some(Message::Quit) => break,
            Some(Message::Tidy) => {
                desk.wanted.clear();
                let free_mb = disk::space(home.root()).ok().map(|s| s.free_mb);
                let work = scheduler.to_clean(clean::upgraded_at(home), free_mb);
                let work = work.unwrap_or_else(|error| {
                    say!("nothing is deleted this time: {error}");
                    clean::Order::default()
                });
                let _ = order.send(work);
            }
            Some(Message::Tidied(done)) => {
                if done != clean::Done::default() {
                    say!(
                        "deleted: {} old jobs, {} logs of others ({} MB)",
                        done.gone.len(),
                        done.logs,
                        done.freed_mb
                    );
                }
                if let Err(error) = scheduler.cleaned(&done.gone) {
                    say!("the ledger keeps what was deleted until the next time: {error}");
                }
            }
            Some(Message::Ask(request, stream, id)) => {
                desk.handle(&mut scheduler, &machine, request, stream, id)
            }
            Some(Message::GpuLimit(limit)) => {
                machine.gpu_limit_mb = limit;
                scheduler.set_gpu_limit(limit);
            }
            Some(Message::Gone(id)) => {
                desk.waiting.remove(&id);
            }
            Some(Message::Look) | None => {}
        }
        pace = scheduler.tick();
    }
    // Jobs are left alone. They go on without us.
    scheduler.shut_down().map_err(text)?;
    let _ = fs::remove_file(home.socket());
    say!("shut down");
    Ok(())
}

/// Wait until then. Whatever else comes in is of no interest yet.
fn is_told_to_quit(inbox: &Receiver<Message>, until_ms: Option<u64>) -> bool {
    loop {
        match next(inbox, None, until_ms) {
            Some(Message::Quit) => return true,
            Some(_) => {}
            None => return false,
        }
    }
}

fn open_ledger(
    home: &Home,
    jobs_exist: bool,
    present: &Present,
) -> Result<SqliteStore, StoreError> {
    let mut store = match SqliteStore::open(home, jobs_exist) {
        Err(why @ (StoreError::Broken(_) | StoreError::Lost)) => {
            say!("{why}, so it is put together again from the job folders");
            rebuild(home, &why, present)?
        }
        opened => opened?,
    };
    store.try_to_write()?;
    Ok(store)
}

/// The ledger cannot be written, perhaps because the disk is full. Nobody else
/// deletes old logs now. The ledger may not know the latest, so the folder of
/// the job has to say as well that nothing has run since.
fn make_room(home: &Home, rules: &Rules) {
    let before = SystemClock.wall_ms() - clean::HOUR_MS;
    let ended = SqliteStore::ended_before(home, before).unwrap_or_default();
    let ended = ended
        .into_iter()
        .filter(|&(job, _, n)| clean::was_the_last(home, job, n))
        .map(|(job, at, _)| (job, at))
        .collect();
    // Only as much as is needed now. Everything else is for later.
    let order = clean::Order {
        ended,
        log_total_mb: clean::ANY_MB,
        room: Some((before, rules.disk_min_mb)),
        ..clean::Order::default()
    };
    let done = clean::clean(home, &order, &Wanted::default());
    if done != clean::Done::default() {
        say!("deleted: {} old logs ({} MB)", done.logs, done.freed_mb);
    }
}

/// Why no request can be taken at the moment, if so.
type Excuse = Arc<Mutex<Option<ErrorReply>>>;

fn set(excuse: &Excuse, why: Option<ErrorReply>) {
    *excuse.lock().unwrap_or_else(PoisonError::into_inner) = why;
}

/// While there are jobs, the machine must not go to sleep just because nobody
/// touches it.
#[derive(Default)]
struct StayAwake {
    wish: Option<Awake>,
    failed: bool,
}

impl StayAwake {
    fn while_busy(&mut self, busy: bool) {
        if !busy {
            self.wish = None;
        } else if self.wish.is_none() && !self.failed {
            match Awake::new() {
                Ok(wish) => self.wish = Some(wish),
                Err(error) => {
                    // Only once. Jobs run anyway.
                    self.failed = true;
                    say!("warning: the machine may go to sleep while jobs run: {error}");
                }
            }
        }
    }
}

/// Say when each of them begins and ends.
fn log_alarms(now: &[Alarm], before: &mut Vec<Alarm>) {
    let is_in = |alarm: &Alarm, all: &[Alarm]| {
        let same = |a: &&Alarm| (&a.kind, a.job) == (&alarm.kind, alarm.job);
        all.iter().find(same).is_some()
    };
    let of = |alarm: &Alarm| alarm.job.map_or(String::new(), |id| format!(" (job {id})"));
    for alarm in now.iter().filter(|a| !is_in(a, before)) {
        say!("alarm {}{}: {}", alarm.kind, of(alarm), alarm.text);
    }
    for alarm in before.iter().filter(|a| !is_in(a, now)) {
        say!("alarm {}{} is over", alarm.kind, of(alarm));
    }
    if before != now {
        *before = now.to_vec();
    }
}

/// Say once about each process that is not stopped which one it is, and why.
fn announce(left: &[(JobId, &LeftAlone)], before: &HashSet<(JobId, u64)>) -> HashSet<(JobId, u64)> {
    for (job, l) in left {
        if l.came_with.is_none() && !before.contains(&(*job, l.ident.unique)) {
            say!(
                "warning: job {job}: process {} ({}) is left alone: {}",
                l.ident.pid,
                l.name,
                l.why
            );
        }
    }
    left.iter().map(|(job, l)| (*job, l.ident.unique)).collect()
}

/// Somebody whom we cannot do without.
fn spawn_for_good(name: &str, work: impl FnOnce() + Send + 'static) -> Result<(), String> {
    spawn(name, move || {
        let _guard = EndTogether;
        work();
    })
}

fn spawn(name: &str, work: impl FnOnce() + Send + 'static) -> Result<(), String> {
    thread::Builder::new()
        .name(name.into())
        .stack_size(256 * 1024)
        .spawn(work)
        .map(|_| ())
        .map_err(text)
}

fn next(
    inbox: &Receiver<Message>,
    rest_ms: Option<u64>,
    deadline_ms: Option<u64>,
) -> Option<Message> {
    let by_deadline = deadline_ms.map(|t| t.saturating_sub(SystemClock.elapsed_ms()));
    let limit = match (rest_ms, by_deadline) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    match limit {
        Some(ms) => match inbox.recv_timeout(Duration::from_millis(ms)) {
            Ok(message) => Some(message),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Message::Quit),
        },
        None => Some(inbox.recv().unwrap_or(Message::Quit)),
    }
}

fn wait_for_signals(signals: &[i32], tell: &Sender<Message>, quit: &AtomicBool) {
    let set = sys::signal_set(signals);
    loop {
        let mut signal = 0;
        // SAFETY: the set is valid and blocked in every thread.
        if unsafe { libc::sigwait(&raw const set, &raw mut signal) } != 0 {
            continue;
        }
        let message = if signal == libc::SIGCHLD {
            Message::Look
        } else {
            quit.store(true, Ordering::SeqCst);
            Message::Quit
        };
        if tell.send(message).is_err() {
            return;
        }
    }
}

/// Once a second while there are jobs: refresh the lists of processes. Runs on
/// its own so that a slow disk cannot hold it up.
fn follow_processes(home: &Home, rosters: &Rosters, program: &Path) {
    let mut markers = Markers::default();
    loop {
        rosters.wait_for_work();
        let _ = rosters.refresh(home, &mut markers, &|who| open::ask(program, who));
        thread::sleep(Duration::from_secs(1));
    }
}

/// What has to be done now and then, and can wait for a slow disk.
struct House {
    home: Home,
    limits: Arc<Limits>,
    wanted: Wanted,
}

#[derive(Default)]
struct Limits {
    disk_min_mb: AtomicU64,
    log_total_mb: AtomicU64,
    /// Logs that have been finished since somebody last looked.
    new: Mutex<Vec<PathBuf>>,
}

impl Limits {
    fn set(&self, rules: &Rules) {
        let limits = [
            (&self.disk_min_mb, rules.disk_min_mb),
            (&self.log_total_mb, rules.log_total_mb),
        ];
        for (limit, value) in limits {
            limit.store(value, Ordering::Relaxed);
        }
    }

    fn written(&self, home: &Home, runs: Vec<(JobId, u32)>) {
        if !runs.is_empty() {
            let logs = runs.into_iter().map(|(job, n)| home.job(job).log(n));
            let mut new = self.new.lock().unwrap_or_else(PoisonError::into_inner);
            new.extend(logs);
        }
    }

    /// How much room the new ones take.
    fn new_bytes(&self) -> u64 {
        let mut new = self.new.lock().unwrap_or_else(PoisonError::into_inner);
        let new = std::mem::take(&mut *new);
        let size = |log: PathBuf| fs::metadata(log).map_or(0, |m| m.blocks() * 512);
        new.into_iter().map(size).sum()
    }
}

impl House {
    const PAUSE: Duration = Duration::from_secs(10);
    const HOUR: Duration = Duration::from_secs(3_600);
    /// If there is little room left, look more often.
    const SOON: Duration = Duration::from_secs(300);
    const MINUTE: Duration = Duration::from_secs(60);
    const SIGNALS: u64 = 10 << 20;

    fn keep(&self, tell: &Sender<Message>, orders: &Receiver<clean::Order>) {
        let spare = Spare::new(&self.home);
        let mut last: Option<Instant> = None;
        let mut said = None;
        let mut new_bytes = 0;
        loop {
            let line_mb = self.limits.disk_min_mb.load(Ordering::Relaxed);
            let trouble = spare.restore(line_mb).err().map(|e| e.to_string());
            if let Some(trouble) = trouble.as_ref().filter(|t| said.as_ref() != Some(*t)) {
                say!("warning: no room could be set aside for the ledger: {trouble}");
            }
            said = trouble;
            let _ = logbook::rotate(&self.home.signal_log(), Self::SIGNALS);
            let is_low = disk::space(self.home.root()).is_ok_and(|s| s.free_mb < line_mb);
            // In an hour many jobs can write far more than all logs may take.
            new_bytes += self.limits.new_bytes();
            let most = self.limits.log_total_mb.load(Ordering::Relaxed) << 20;
            let pause = match is_low {
                _ if new_bytes > most / 20 => Self::MINUTE,
                true => Self::SOON,
                false => Self::HOUR,
            };
            if last.is_none_or(|t| t.elapsed() >= pause) {
                (last, new_bytes) = (Some(Instant::now()), 0);
                let _ = tell.send(Message::Tidy);
                let Ok(order) = orders.recv() else {
                    return;
                };
                let done = clean::clean(&self.home, &order, &self.wanted);
                let _ = tell.send(Message::Tidied(done));
            }
            thread::sleep(Self::PAUSE);
        }
    }
}

/// Until it is known, GPU jobs run one at a time.
fn ask_for_gpu_limit(program: &Path, tell: &Sender<Message>) {
    let mut pause_secs = 10;
    let mut said = None;
    loop {
        let limit = gpu::ask_child(program);
        let error = limit.as_ref().err().map(ToString::to_string);
        if let Some(error) = error.as_ref().filter(|e| said.as_ref() != Some(*e)) {
            say!("warning: macOS does not say how much memory the GPU may use: {error}");
        }
        said = error;
        let known = limit.is_ok();
        if tell.send(Message::GpuLimit(limit.ok())).is_err() || known {
            return;
        }
        thread::sleep(Duration::from_secs(pause_secs));
        pause_secs = 60;
    }
}

pub fn open_socket(home: &Home) -> io::Result<UnixListener> {
    // We hold the lock, so whatever is there was left behind.
    match fs::remove_file(home.socket()) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let listener = match UnixListener::bind(home.socket()) {
        // Even this needs room, and without it nobody hears what is wrong.
        Err(_) if Spare::new(home).give_up() => UnixListener::bind(home.socket()),
        listener => listener,
    }?;
    fs::set_permissions(home.socket(), fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn accept(listener: &UnixListener, tell: &Sender<Message>, excuse: &Excuse) {
    let mut last_id = 0;
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            thread::sleep(Duration::from_millis(100));
            continue;
        };
        last_id += 1;
        let (id, tell, excuse) = (last_id, tell.clone(), excuse.clone());
        let _ = thread::Builder::new()
            .name("client".into())
            .stack_size(128 * 1024)
            .spawn(move || listen(stream, id, &tell, &excuse));
    }
}

/// Read one request, pass it on, then notice when the client leaves.
fn listen(mut stream: UnixStream, id: u64, tell: &Sender<Message>, excuse: &Excuse) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut line = Vec::new();
    let mut reader = BufReader::new((&stream).take(MAX_REQUEST + 1));
    let read = reader.read_until(b'\n', &mut line);
    drop(reader);
    if read.is_err() || line.is_empty() {
        return;
    }
    if line.len() as u64 > MAX_REQUEST {
        return send(&stream, &Reply::Error(ErrorReply::too_big()));
    }
    let mut request = match Envelope::open(&line) {
        Ok(request) => request,
        Err(error) => return send(&stream, &Reply::Error(error)),
    };
    let why_not = excuse.lock().map_or(None, |e| e.clone());
    if let Some(error) = why_not {
        return send(&stream, &Reply::Error(error));
    }
    // From here, so that a busy scheduler is not mistaken for a missing one.
    let received = Reply::Received {
        version: VERSION.into(),
    };
    send(&stream, &received);
    // Also from here, because a folder on a dead network drive can hang.
    if let Request::Submit(submit) = &mut request {
        match real_folder(&submit.cwd) {
            Some(real) => submit.cwd = real,
            None => submit.folder_is_gone = true,
        }
    }
    let Ok(answer) = stream.try_clone() else {
        return;
    };
    if tell.send(Message::Ask(request, answer, id)).is_err() {
        return;
    }
    let _ = stream.set_read_timeout(None);
    let _ = stream.read(&mut [0]);
    let _ = tell.send(Message::Gone(id));
}

/// Links resolved, so that rules about folders cannot be got around by chance.
fn real_folder(path: &str) -> Option<String> {
    let real = Path::new(path)
        .is_absolute()
        .then(|| fs::canonicalize(path).ok())
        .flatten()
        .filter(|real| real.is_dir())?;
    real.into_os_string().into_string().ok()
}

/// Not for the thread that looks after the jobs: whoever reads slowly would
/// hold it up.
fn send(stream: &UnixStream, reply: &Reply) {
    let Ok(line) = disk::to_json(reply) else {
        return;
    };
    let end = Instant::now() + SEND_LIMIT;
    let mut rest = &line[..];
    while !rest.is_empty() {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() || stream.set_write_timeout(Some(left)).is_err() {
            return;
        }
        // Little by little, because the time-out begins anew whenever the
        // other side takes something.
        match (&mut &*stream).write(&rest[..rest.len().min(8_192)]) {
            Ok(0) => return,
            Ok(written) => rest = &rest[written..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            // The client may be gone. That is its business.
            Err(_) => return,
        }
    }
}

/// The last word to this client, from a thread of its own.
fn answer(stream: UnixStream, reply: Reply) {
    answer_with(stream, move || reply);
}

/// The same with an answer that takes a while.
fn answer_with(stream: UnixStream, reply: impl FnOnce() -> Reply + Send + 'static) {
    let kept = stream.try_clone();
    let sent = spawn("answer", move || {
        send(&stream, &reply());
        hang_up(&stream);
    });
    if sent.is_err()
        && let Ok(stream) = kept
    {
        // Then it hears nothing, which is better than nobody watching.
        hang_up(&stream);
    }
}

struct Waiting {
    job: JobId,
    stream: UnixStream,
    deadline_ms: Option<u64>,
}

/// What the biggest programs outside of the queue are, and when that was.
type LastOutside = Arc<Mutex<Option<(u64, Vec<Outside>)>>>;

/// Talks to the clients.
struct Desk {
    home: Home,
    rosters: Arc<Rosters>,
    loads: Arc<Loads>,
    shown: Shown,
    outside: LastOutside,
    waiting: BTreeMap<u64, Waiting>,
    wanted: Wanted,
    /// The settings that somebody has chosen, of those in use.
    keys: BTreeSet<String>,
}

impl Desk {
    fn job(&self, view: &View) -> Reply {
        Reply::Job(Box::new(JobReply::new(view, &self.home)))
    }

    /// Tell somebody all about a job. That takes a moment, and nobody else waits
    /// for it. `outside`: also whom it waits for outside of the queue, which can
    /// take seconds.
    fn tell_all<M: MemoryReader>(
        &self,
        scheduler: &Mac<M>,
        view: &View,
        outside: bool,
        stream: UnixStream,
    ) {
        let mut reply = JobReply::new(view, &self.home);
        let job = view.entry.job.clone();
        let is_active = view.entry.attempt.as_ref().is_some_and(Attempt::is_active);
        if is_active {
            reply.load = Some(self.load());
        }
        let shown = self.shown.clone();
        let rules = reply.finished.then(|| scheduler.rules().clone());
        let outside = (outside && view.waits_for_memory).then(|| self.outside());
        answer_with(stream, move || {
            if !is_active && reply.attempt > 0 {
                reply.load_of_run = shown.load(reply.job, reply.attempt);
            }
            if let Some(rules) = rules {
                let advice = shown.advice(job, rules);
                reply.advice = advice.into_iter().map(|a| a.text).collect();
            }
            if let Some(outside) = outside {
                reply.outside = outside();
            }
            Reply::Job(Box::new(reply))
        });
    }

    fn load(&self) -> LoadReply {
        let now = self.loads.now();
        now.map_or_else(LoadReply::default, |now| {
            LoadReply::new(&now.sample, now.at)
        })
    }

    fn next_deadline(&self) -> Option<u64> {
        self.waiting.values().filter_map(|w| w.deadline_ms).min()
    }

    fn answer_finished<M: MemoryReader>(&mut self, scheduler: &Mac<M>) {
        let now = SystemClock.elapsed_ms();
        let mut done = Vec::new();
        for (&id, waiting) in &self.waiting {
            let late = waiting.deadline_ms.is_some_and(|t| now >= t);
            let found = match scheduler.view(waiting.job) {
                Ok(view) if !view.entry.job.state.is_finished() && !late => continue,
                // The job is not to blame if the ledger cannot be asked now.
                Err(Refusal::Slow | Refusal::CannotSave(_)) if !late => continue,
                found => found,
            };
            done.push((id, found));
        }
        for (id, found) in done {
            let Some(waiting) = self.waiting.remove(&id) else {
                continue;
            };
            match found {
                Ok(view) => self.tell_all(scheduler, &view, false, waiting.stream),
                Err(refusal) => answer(waiting.stream, Reply::Error(refusal.into())),
            }
        }
    }

    fn handle<M: MemoryReader>(
        &mut self,
        scheduler: &mut Mac<M>,
        machine: &Machine,
        request: Request,
        stream: UnixStream,
        id: u64,
    ) {
        let result = match request {
            Request::Wait { job, timeout_ms } => {
                let deadline_ms = timeout_ms.map(|t| SystemClock.elapsed_ms().saturating_add(t));
                let waiting = Waiting {
                    job,
                    stream,
                    deadline_ms,
                };
                self.waiting.insert(id, waiting);
                return;
            }
            Request::Status { job } => match scheduler.view(job) {
                Ok(view) => return self.tell_all(scheduler, &view, true, stream),
                Err(refusal) => Reply::Error(refusal.into()),
            },
            Request::Submit(submit) => match self.submit(scheduler, *submit) {
                Ok(reply) => reply,
                Err(error) => Reply::Error(error),
            },
            Request::Cancel { job, who, force } => self.reply(scheduler.cancel(job, &who, force)),
            Request::Retry {
                job,
                seen,
                need_mb,
                stop_mb,
                shares,
            } => {
                let wish = Retry {
                    seen,
                    need_mb,
                    stop_mb,
                    shares,
                };
                self.wanted.keep(job);
                self.reply(scheduler.retry(job, wish))
            }
            Request::Level { job, level, who } => self.reply(scheduler.set_level(job, level, &who)),
            Request::Rerun { job } => {
                self.wanted.keep(job);
                self.reply(scheduler.rerun(job))
            }
            Request::StopForMemory { job } => self.reply(scheduler.stop_for_memory(job)),
            Request::List { state, limit } => match scheduler.list(state, limit) {
                Ok(all) => {
                    let config = settings::describe(&self.home, scheduler.rules(), machine);
                    Reply::List(Box::new(ListReply::new(&all, config, &self.home)))
                }
                Err(refusal) => Reply::Error(refusal.into()),
            },
            Request::Machine {} => {
                let own = proc::find(std::process::id().cast_signed());
                let mut reply = MachineReply::new(
                    scheduler.machine(),
                    own.map(|p| p.ident.unique),
                    settings::describe(&self.home, scheduler.rules(), machine),
                    self.waiting.len(),
                );
                reply.load = self.load();
                let (shown, rules) = (self.shown.clone(), scheduler.rules().clone());
                return answer_with(stream, move || {
                    let advice = shown.all_advice(rules).into_iter();
                    reply.advice = advice
                        .map(|(job, advice)| AdviceReply {
                            kind: job.kind.unwrap_or_default(),
                            job: job.id,
                            advice: advice.into_iter().map(|a| a.text).collect(),
                        })
                        .collect();
                    Reply::Machine(Box::new(reply))
                });
            }
            Request::Settings {} => {
                let (state, rules) = (scheduler.machine(), scheduler.rules());
                let reply = settings::show(&self.home, machine, rules, &self.keys, &state);
                Reply::Settings(Box::new(reply))
            }
            Request::Reload {} => match settings::reload(&self.home, machine) {
                Ok(loaded) => {
                    say!("the configuration has been reloaded");
                    scheduler.set_rules(loaded.rules, None);
                    self.keys = loaded.keys;
                    Reply::Done(DoneReply {
                        message: "the settings in the file are in use now".into(),
                        hints: loaded.hints,
                    })
                }
                Err(error) => Reply::Error(error),
            },
            Request::GpuResume { reset, who } => match scheduler.gpu_resume(reset, &who) {
                Ok(changed) => Reply::Done(DoneReply {
                    message: if changed {
                        "GPU jobs may start again".into()
                    } else {
                        "nothing to do: GPU jobs were not held back".into()
                    },
                    hints: Vec::new(),
                }),
                Err(refusal) => Reply::Error(refusal.into()),
            },
        };
        answer(stream, result);
    }

    fn reply(&self, result: Result<View, Refusal>) -> Reply {
        match result {
            Ok(view) => self.job(&view),
            Err(refusal) => Reply::Error(refusal.into()),
        }
    }

    /// Name the programs that have the memory that a job waits for. That can take
    /// seconds, so it is not done here.
    fn outside(&self) -> impl FnOnce() -> Vec<Outside> + Send + use<> {
        let known = self.outside.clone();
        let mut ours = self.rosters.everybody();
        ours.extend(proc::find(std::process::id().cast_signed()).map(|p| p.ident.unique));
        move || {
            // Whoever comes second waits for the answer of the first.
            let mut known = known.lock().unwrap_or_else(PoisonError::into_inner);
            let now = SystemClock.elapsed_ms();
            if known
                .as_ref()
                .is_none_or(|(at, _)| now.saturating_sub(*at) >= OUTSIDE_MS)
            {
                let found = biggest_outside(&ours, OUTSIDE).unwrap_or_default();
                *known = Some((SystemClock.elapsed_ms(), found));
            }
            known.as_ref().map_or_else(Vec::new, |(_, o)| o.clone())
        }
    }

    fn submit<M: MemoryReader>(
        &self,
        scheduler: &mut Mac<M>,
        submit: Submit,
    ) -> Result<Reply, ErrorReply> {
        if submit.command.first().is_none_or(String::is_empty) {
            return Err(ErrorReply::bad_value("the command is empty"));
        }
        let new = NewJob {
            request_id: submit.request_id,
            command: submit.command,
            cwd: submit.cwd,
            need_mb: submit.need_mb,
            stop_mb: submit.stop_mb,
            remind_secs: submit.remind_secs,
            level: submit.level,
            can_stop: submit.can_stop,
            uses_gpu: submit.uses_gpu,
            // What was not said is added by the scheduler.
            shares: submit.shares.clone(),
            sent_shares: submit.shares,
            kind: submit.kind,
            submitted_by: submit.submitted_by,
            line: Line::default(),
        };
        if submit.folder_is_gone {
            let view = scheduler.submit_without_folder(new)?;
            return Ok(self.taken(scheduler, &view));
        }
        let env = submit.env;
        let home = self.home.clone();
        let write: WriteJob = Box::new(move |job, new, ledger_id| {
            let spec = Spec {
                ledger_id: ledger_id.to_owned(),
                job,
                request_id: new.request_id.clone(),
                command: new.command.clone(),
                cwd: new.cwd.clone(),
                need_mb: new.need_mb,
                stop_mb: new.stop_mb,
                remind_secs: new.remind_secs,
                level: new.level,
                can_stop: new.can_stop,
                uses_gpu: new.uses_gpu,
                shares: Some(new.shares.clone()),
                kind: new.kind.clone(),
                submitted_by: new.submitted_by.clone(),
                submitted_at: SystemClock.wall_ms(),
            };
            write_job_files(&home, &spec, &disk::to_json(&env)?)
        });
        let view = scheduler.submit(new, write)?;
        Ok(self.taken(scheduler, &view))
    }

    /// The answer to a submission.
    fn taken<M: MemoryReader>(&self, scheduler: &Mac<M>, view: &View) -> Reply {
        let mut reply = JobReply::new(view, &self.home);
        reply.explain(config::why_levels_are_idle(&scheduler.rules().order));
        if view.is_known {
            let ms = SystemClock.wall_ms() - view.entry.job.submitted_at;
            reply.was_sent_before(u64::try_from(ms / 1_000).unwrap_or(0));
        }
        Reply::Job(Box::new(reply))
    }
}

fn hang_up(stream: &UnixStream) {
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

/// Runs before the job is saved in the ledger. The ledger's own full sync then
/// makes these files safe as well.
fn write_job_files(home: &Home, spec: &Spec, env: &[u8]) -> io::Result<()> {
    let dir = home.job(spec.job);
    match fs::DirBuilder::new().mode(0o700).create(dir.root()) {
        Ok(()) => {}
        // A submission that was cut off may have left these two files behind.
        // Anything else means that the number was really used.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            for item in fs::read_dir(dir.root())? {
                let path = item?.path();
                if path != dir.spec() && path != dir.env() {
                    return Err(io::Error::other(format!(
                        "unexpected file {}",
                        path.display()
                    )));
                }
            }
        }
        Err(error) => return Err(error),
    }
    disk::write_plain(&dir.spec(), &disk::to_json(spec)?)?;
    disk::write_plain(&dir.env(), env)?;
    disk::plain_sync_folder(dir.root())?;
    disk::plain_sync_folder(&home.jobs())
}

impl From<StoreError> for ErrorReply {
    fn from(error: StoreError) -> Self {
        Refusal::from(error).into()
    }
}
