//! Finding processes and telling them apart.
//!
//! A run's processes are found in several independent ways: the lock and the
//! output that they inherited, the list we keep of them and their children,
//! their session, and the marker in their environment. None is enough alone.
//! Python and Node close the lock for their children, macOS hides the
//! environment of its own programs such as `/bin/sh`, and the list is only as
//! fresh as the last look.
//!
//! Being found is not enough to be stopped. See [`Roster::ours`].

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::open::{self, FileId};
use super::signal::{self, Ours, Outcome};
use super::{disk, lock, shared};
use crate::core::model::JobId;
use crate::core::reconcile::Paper;
use crate::name::{JOB_ENV, NAME, RUN};
use crate::paths::Home;
use crate::ports::{Ident, LeftAlone, Presence, Processes, StartPaper, Usage};

/// `struct proc_uniqidentifierinfo`, which the SDK does not publish.
#[repr(C)]
struct UniqueInfo {
    uuid: [u8; 16],
    unique: u64,
    /// The process that created this one. It does not change when that
    /// process dies, unlike the ordinary parent number.
    parent: u64,
    id_version: i32,
    parent_id_version: i32,
    reserved: [u64; 2],
}
const PROC_PIDUNIQIDENTIFIERINFO: i32 = 17;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Proc {
    pub ident: Ident,
    pub parent: u64,
    /// Changes when the process loads another program.
    pub version: i32,
    /// The one that its creator had at that moment. No two processes ever have
    /// the same, and it stays even if macOS names launchd as `parent` later. 0
    /// if macOS does not say.
    pub parent_version: i32,
}

/// The living process with this number. Zombies do not count as living.
pub fn find(pid: i32) -> Option<Proc> {
    look_up(pid, false)
}

/// Like `find`, but also if it has ended and waits to be collected.
pub fn find_own_child(pid: i32) -> Option<Ident> {
    look_up(pid, true).map(|p| p.ident)
}

fn look_up(pid: i32, zombies_too: bool) -> Option<Proc> {
    // SAFETY: the kernel writes at most the given number of bytes.
    unsafe {
        let mut info: UniqueInfo = std::mem::zeroed();
        let size = size_of::<UniqueInfo>() as i32;
        let got = libc::proc_pidinfo(
            pid,
            PROC_PIDUNIQIDENTIFIERINFO,
            u64::from(zombies_too),
            (&raw mut info).cast(),
            size,
        );
        // Older systems fill only the first 40 bytes.
        (got >= 32).then_some(Proc {
            ident: Ident {
                pid,
                unique: info.unique,
            },
            parent: info.parent,
            version: info.id_version,
            parent_version: info.parent_id_version,
        })
    }
}

/// The group that macOS put a process into when launchd started its oldest
/// ancestor: one for each background service, one for each app. Children stay
/// in the group and cannot leave it. So whatever is in the group of our
/// scheduler was started by it, while an app that a job opens through macOS
/// gets a group of its own.
pub fn coalition(pid: i32) -> Option<u64> {
    const PROC_PIDCOALITIONINFO: i32 = 20;
    let mut info = [0u64; 5];
    let size = size_of_val(&info) as i32;
    // SAFETY: the kernel writes at most the given number of bytes.
    let got =
        unsafe { libc::proc_pidinfo(pid, PROC_PIDCOALITIONINFO, 0, (&raw mut info).cast(), size) };
    (got == size && info[0] != 0).then_some(info[0])
}

/// Whether a process is connected to a terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Terminal {
    Yes,
    No,
    /// The process has ended since it was found.
    Gone,
    /// It is there, but macOS does not say.
    Unknown,
}

/// The number of the parent and the flags. Unlike the long form, this one also
/// answers for processes of others: `login`, which opens many terminals,
/// belongs to root.
fn parent_and_flags(pid: i32) -> Option<(i32, u32)> {
    const PROC_PIDT_SHORTBSDINFO: i32 = 13;
    const PARENT: usize = 1;
    const FLAGS: usize = 8;
    let mut info = [0u32; 16];
    let size = size_of_val(&info) as i32;
    // SAFETY: the kernel writes at most the given number of bytes.
    let got =
        unsafe { libc::proc_pidinfo(pid, PROC_PIDT_SHORTBSDINFO, 0, (&raw mut info).cast(), size) };
    (got == size).then_some((info[PARENT].cast_signed(), info[FLAGS]))
}

fn terminal(who: &Ident) -> Terminal {
    const PROC_FLAG_CONTROLT: u32 = 0x80;
    let flags = parent_and_flags(who.pid).map(|(_, flags)| flags);
    // Asked last, so the answer cannot be about a later user of the number.
    if !is_alive(who) {
        return Terminal::Gone;
    }
    match flags {
        Some(flags) if flags & PROC_FLAG_CONTROLT != 0 => Terminal::Yes,
        Some(_) => Terminal::No,
        None => Terminal::Unknown,
    }
}

pub fn is_alive(who: &Ident) -> bool {
    find(who.pid).is_some_and(|p| p.ident == *who)
}

/// Every living process, oldest first.
pub fn all() -> io::Result<Vec<Proc>> {
    // SAFETY: a null buffer asks for the number of processes; the second call
    // gets the true size of the buffer in bytes.
    let pids = unsafe {
        let count = libc::proc_listallpids(std::ptr::null_mut(), 0);
        if count <= 0 {
            return Err(io::Error::last_os_error());
        }
        let mut pids = vec![0i32; count as usize + 256];
        let bytes = i32::try_from(pids.len() * size_of::<i32>()).map_err(io::Error::other)?;
        let got = libc::proc_listallpids(pids.as_mut_ptr().cast(), bytes);
        if got <= 0 {
            return Err(io::Error::last_os_error());
        }
        pids.truncate(got as usize);
        pids
    };
    let mut found: Vec<Proc> = pids
        .into_iter()
        .filter(|&p| p > 0)
        .filter_map(find)
        .collect();
    found.sort_by_key(|p| p.ident.unique);
    Ok(found)
}

pub fn name(pid: i32) -> String {
    let mut buffer = [0u8; 64];
    // SAFETY: at most `buffer.len()` bytes are written.
    let got = unsafe { libc::proc_name(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    String::from_utf8_lossy(&buffer[..usize::try_from(got).unwrap_or(0)]).into_owned()
}

/// Physical memory charged to a process, GPU memory included.
pub fn footprint(pid: i32) -> Option<u64> {
    footprints(pid).map(|(now, _)| now)
}

/// The same, and the most that it has ever been. macOS keeps that as long as
/// the process is there.
fn footprints(pid: i32) -> Option<(u64, u64)> {
    // SAFETY: `info` is large enough for the requested version.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        let rc = libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast());
        (rc == 0).then_some((info.ri_phys_footprint, info.ri_lifetime_max_phys_footprint))
    }
}

/// The value of our marker in the environment of a process, if macOS lets us
/// see it. For its own programs it does not, and does not say so.
pub fn marker(pid: i32) -> Option<String> {
    variable(pid, JOB_ENV)
}

/// The same for any other name.
pub fn variable(pid: i32, name: &str) -> Option<String> {
    variable_in(&started_with(pid)?, name)
}

/// The file that a process of ours was started from, as whoever started it has
/// named it. Something else may have that name by now.
pub fn program(pid: u32) -> Option<PathBuf> {
    let data = started_with(i32::try_from(pid).ok()?)?;
    let name = data.get(4..)?.split(|&b| b == 0).next()?;
    Some(OsStr::from_bytes(name).into())
}

/// Somebody other than us who runs the program in this file, whatever it was
/// called when that was started.
pub fn running_from(path: &Path) -> io::Result<Option<i32>> {
    let file = std::fs::canonicalize(path)?;
    let own = i32::try_from(std::process::id()).ok();
    let mut others = all()?.into_iter().map(|p| p.ident.pid);
    Ok(others.find(|&pid| Some(pid) != own && file_of(pid).as_ref() == Some(&file)))
}

/// Where macOS says that the program of this process is now.
fn file_of(pid: i32) -> Option<PathBuf> {
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the length is that of the buffer.
    let got = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
    path.truncate(usize::try_from(got).ok().filter(|&n| n > 0)?);
    Some(OsStr::from_bytes(&path).into())
}

/// Whether this is a service of macOS that runs only because somebody has asked
/// for what it does, for example while it uses the GPU. macOS starts one for each
/// program that needs it, and it ends with that program.
///
/// `None`: macOS does not say, or it is just becoming another program.
fn is_on_call(proc: &Proc) -> Option<bool> {
    let pid = proc.ident.pid;
    let (parent, _) = parent_and_flags(pid)?;
    let file = file_of(pid)?;
    let answer = u64::try_from(parent) == Ok(LAUNCHD)
        && proc.parent == LAUNCHD
        && is_service_program(&file)
        && disk::is_part_of_macos(&file)?;
    // Asked last, so all of this was about the same program.
    (find(pid).as_ref() == Some(proc)).then_some(answer)
}

/// Whether the file is laid out as `Name.xpc/Contents/MacOS/Name`. Only launchd
/// can run such a program: started in any other way it gives up at once.
fn is_service_program(file: &Path) -> bool {
    let above = |n: usize| file.ancestors().nth(n).and_then(Path::file_name);
    let bundle = above(3).map(Path::new).and_then(Path::extension);
    bundle == Some(OsStr::new("xpc"))
        && above(2) == Some(OsStr::new("Contents"))
        && above(1) == Some(OsStr::new("MacOS"))
}

/// Are we part of a job? If our own environment does not say so, somebody in
/// between may have cleared it, so everybody through whom we were started is
/// looked at.
pub fn are_in_a_job() -> bool {
    if std::env::var_os(JOB_ENV).is_some() {
        return true;
    }
    // SAFETY: no pointers.
    let mut pid = unsafe { libc::getppid() };
    for _ in 0..200 {
        if pid <= 1 {
            break;
        }
        if let Some(data) = started_with(pid)
            && (variable_in(&data, JOB_ENV).is_some() || is_supervisor(&data))
        {
            return true;
        }
        let Some((parent, _)) = parent_and_flags(pid) else {
            break;
        };
        pid = parent;
    }
    false
}

/// Whether it was started as `<our program> run-attempt ...`.
fn is_supervisor(data: &[u8]) -> bool {
    let mut words = data.get(4..).unwrap_or_default().split(|&b| b == 0);
    let program = words.next().unwrap_or_default();
    let program = program.rsplit(|&b| b == b'/').next().unwrap_or_default();
    let mut arguments = words.skip_while(|word| word.is_empty()).skip(1);
    // Whoever installs it may add the version to the name.
    program.starts_with(NAME.as_bytes()) && arguments.next() == Some(RUN.as_bytes())
}

/// The program, its arguments and its environment, see `variable_in`.
fn started_with(pid: i32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = 0usize;
    // SAFETY: first call asks for the size, second fills at most that much.
    let data = unsafe {
        if libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        let mut data = vec![0u8; size];
        if libc::sysctl(
            mib.as_mut_ptr(),
            3,
            data.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        ) != 0
        {
            return None;
        }
        data.truncate(size);
        data
    };
    Some(data)
}

/// What the machine tells about a process besides its identity.
pub trait Clues {
    fn marker(&mut self, proc: &Proc) -> Option<String>;
    fn session(&self, pid: i32) -> Option<i32>;
    fn coalition(&self, pid: i32) -> Option<u64>;
    fn terminal(&self, who: &Ident) -> Terminal;
    /// See `is_on_call`. If macOS does not say, it is not.
    fn is_on_call(&mut self, proc: &Proc) -> bool;
}

/// What cannot change until a process loads another program, so it needs to be
/// read only once.
#[derive(Default)]
pub struct Markers {
    markers: HashMap<(u64, i32), Option<String>>,
    on_call: HashMap<(u64, i32), bool>,
}

impl Markers {
    fn keep_only(&mut self, table: &[Proc]) {
        let alive: HashSet<_> = table.iter().map(|p| (p.ident.unique, p.version)).collect();
        self.markers.retain(|key, _| alive.contains(key));
        self.on_call.retain(|key, _| alive.contains(key));
    }
}

impl Clues for Markers {
    fn marker(&mut self, proc: &Proc) -> Option<String> {
        self.markers
            .entry((proc.ident.unique, proc.version))
            .or_insert_with(|| marker(proc.ident.pid))
            .clone()
    }

    fn session(&self, pid: i32) -> Option<i32> {
        // SAFETY: no pointers.
        let session = unsafe { libc::getsid(pid) };
        (session > 0).then_some(session)
    }

    fn coalition(&self, pid: i32) -> Option<u64> {
        coalition(pid)
    }

    fn terminal(&self, who: &Ident) -> Terminal {
        terminal(who)
    }

    fn is_on_call(&mut self, proc: &Proc) -> bool {
        let key = (proc.ident.unique, proc.version);
        if let Some(&known) = self.on_call.get(&key) {
            return known;
        }
        let answer = is_on_call(proc);
        // Whoever could not be read is asked about again.
        self.on_call.extend(answer.map(|answer| (key, answer)));
        answer.unwrap_or(false)
    }
}

/// Layout: argument count, program path, NULs, arguments, environment.
fn variable_in(data: &[u8], name: &str) -> Option<String> {
    let (count, rest) = data.split_first_chunk::<4>()?;
    let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
    let path_end = rest.iter().position(|&b| b == 0)?;
    let rest = &rest[path_end..];
    let arguments = &rest[rest.iter().position(|&b| b != 0)?..];
    let key = format!("{name}=");
    arguments
        .split(|&b| b == 0)
        .skip(count)
        .find_map(|entry| entry.strip_prefix(key.as_bytes()))
        .map(|value| String::from_utf8_lossy(value).into_owned())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Known {
    #[serde(flatten)]
    ident: Ident,
    name: String,
    /// Looks in a row that did not find it.
    #[serde(default)]
    missed: u8,
    /// Set if it is not to be stopped, see `Roster::ours`.
    left: Option<Why>,
    /// All those through whom it came out of the job, as far as that was seen.
    line: Vec<u64>,
    /// The proof: who has created it, and who that one, up to the supervisor,
    /// which comes first. Each of them as macOS has named it at that time, and
    /// empty until it is proven. It is written down with every signal.
    #[serde(default)]
    came_from: Vec<u64>,
    /// Not to be stopped either, as long as macOS does not say whether it has
    /// a terminal.
    #[serde(skip)]
    unsure: bool,
}

/// Why a process that may belong to a job is left alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// It carries our marker or is in our session. That is reason enough to
    /// expect it to be a part of the job, but not to stop it.
    NotProven,
    Terminal,
    HoldsTerminal,
    Service,
    StartedByOne,
    /// It is in the group of our scheduler, so one of the jobs has started it.
    /// That is all that can be said.
    SomeJob,
}

impl Why {
    /// Only a missing proof can still turn up.
    fn is_final(self) -> bool {
        self != Why::NotProven
    }

    pub fn text(self) -> &'static str {
        match self {
            Why::NotProven => {
                "it looks like a part of this job, but nobody saw what had started it"
            }
            Why::Terminal => "it is connected to a terminal that somebody may be using",
            Why::HoldsTerminal => "it keeps a terminal open that somebody may be using",
            Why::Service => {
                "it has detached itself, as a service does that others may be using by now"
            }
            Why::StartedByOne => "it was started by another process that is left alone",
            Why::SomeJob => "one of the jobs has started it, but nobody saw which one",
        }
    }
}

const UNSURE: &str = "macOS does not say whether somebody may be using it";

/// The processes of one run, as far as they have been seen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Roster {
    pub n: u32,
    pub boot_id: String,
    marker: String,
    supervisor: Option<Ident>,
    coalition: Option<u64>,
    /// The command itself. Its children are recognised by it long after it is
    /// gone, so it is remembered for good.
    main: Option<Ident>,
    known: Vec<Known>,
    /// We are ending the run. Whoever loses its parent from now on has not
    /// detached itself.
    stopping: bool,
    /// Whether the machine has been searched since this list was made or read.
    #[serde(skip)]
    searched: bool,
    /// What may have come out of this run just as well as out of another one.
    #[serde(skip)]
    strays: Vec<LeftAlone>,
    /// Services of macOS that somebody in our group has asked for. They come
    /// and go with whoever needs them, so none of them is a part of the run.
    /// Only what they use counts.
    #[serde(skip)]
    on_call: Vec<LeftAlone>,
    /// In the same group, but certainly started by something else.
    #[serde(skip)]
    outside: HashSet<u64>,
}

impl Roster {
    pub fn new(n: u32, boot_id: &str, marker: String) -> Self {
        Roster {
            n,
            boot_id: boot_id.to_owned(),
            marker,
            supervisor: None,
            coalition: None,
            main: None,
            known: Vec::new(),
            stopping: false,
            searched: false,
            strays: Vec::new(),
            on_call: Vec::new(),
            outside: HashSet::new(),
        }
    }

    pub fn supervised_by(mut self, supervisor: Ident, coalition: Option<u64>) -> Self {
        self.supervisor = Some(supervisor);
        self.coalition = coalition;
        self
    }

    pub fn set_main(&mut self, main: Ident) {
        self.main = Some(main);
    }

    /// Take over what somebody else has found out about the same run: who is
    /// left alone, and who certainly came out of it. That one may have been
    /// watching while we were not.
    pub fn learn(&mut self, other: &Roster) {
        if (self.n, &self.boot_id, &self.marker) != (other.n, &other.boot_id, &other.marker) {
            return;
        }
        let certain = |k: &&Known| k.left.is_none_or(Why::is_final);
        for theirs in other.known.iter().filter(certain) {
            match self.known.iter_mut().find(|k| k.ident == theirs.ident) {
                Some(own) if theirs.left.is_some() => own.left = theirs.left,
                Some(own) if own.left == Some(Why::NotProven) => {
                    (own.left, own.line) = (None, theirs.line.clone());
                    own.came_from.clone_from(&theirs.came_from);
                }
                Some(_) => {}
                None => self.known.push(theirs.clone()),
            }
        }
        self.known.sort_by_key(|k| k.ident.unique);
    }

    /// Bring the list up to date. Returns whether it changed.
    ///
    /// `table` must be sorted oldest first: a child is always younger than the
    /// process that created it, so one pass finds whole families.
    ///
    /// A process that is gone is remembered for one more look. Otherwise a
    /// child it created just before it ended could slip through.
    pub fn update(&mut self, table: &[Proc], clues: &mut dyn Clues) -> bool {
        let before = self.known.clone();
        self.searched = true;
        // Everyone whose children belong to us, and what became of them.
        let mut family: HashMap<u64, Option<Why>> = self
            .known
            .iter()
            .map(|k| (k.ident.unique, k.left))
            .collect();
        for founder in self.supervisor.iter().chain(&self.main) {
            family.insert(founder.unique, None);
        }
        // Nobody else gets this session number while the session exists. After
        // that, whoever has the supervisor's number could start a new one.
        let session = self.supervisor.as_ref().and_then(|s| {
            let now = table.iter().find(|p| p.ident.pid == s.pid);
            now.is_none_or(|p| p.ident == *s).then_some(s.pid)
        });
        let oldest = self.supervisor.as_ref().map_or(0, |s| s.unique);
        let there: HashSet<u64> = table.iter().map(|p| p.ident.unique).collect();
        self.outside.retain(|unique| there.contains(unique));
        let mut alive = BTreeSet::new();
        // Whose terminals are open, by the process that opened them.
        let mut hosts = HashSet::new();
        for proc in table {
            let (pid, unique) = (proc.ident.pid, proc.ident.unique);
            // The supervisor itself, and everything that was there before.
            if unique <= oldest {
                continue;
            }
            // A supervisor starts one process, and that is the command. It is
            // what was submitted, nobody else's, whatever it does.
            if oldest != 0 && proc.parent == oldest && self.main.is_none() {
                self.main = Some(proc.ident.clone());
            }
            let is_main = self.main.as_ref() == Some(&proc.ident);
            // Started by something that was there before, perhaps on our
            // behalf. This has to be written down as well before that one ends.
            let from_outside = proc.parent > LAUNCHD && proc.parent < oldest;
            if !family.contains_key(&unique)
                && (from_outside
                    || self.outside.contains(&proc.parent)
                    || self.outside.contains(&unique))
            {
                if clues.coalition(pid) == self.coalition {
                    self.outside.insert(unique);
                }
                continue;
            }
            // When a process ends, macOS may forget that it created another
            // one. It never names a wrong one. So this has to be written down
            // in time, and what was not cannot be made up for by guessing.
            let mut left = match (family.get(&unique), family.get(&proc.parent)) {
                _ if is_main => None,
                (Some(&known), _) if known.is_none_or(Why::is_final) => known,
                (_, Some(None)) => None,
                (_, Some(Some(Why::NotProven))) | (Some(_), None) => Some(Why::NotProven),
                (_, Some(Some(_))) => Some(Why::StartedByOne),
                (None, None)
                    if session.is_some() && clues.session(pid) == session
                        || clues.marker(proc).as_ref() == Some(&self.marker) =>
                {
                    Some(Why::NotProven)
                }
                (None, None) => continue,
            };
            // Apps opened by a job carry its marker, but are not part of it.
            if let (Some(own), Some(other)) = (self.coalition, clues.coalition(pid))
                && own != other
            {
                continue;
            }
            let terminal = clues.terminal(&proc.ident);
            if terminal == Terminal::Yes {
                hosts.insert(proc.parent);
                if !is_main {
                    left = left.filter(|why| why.is_final()).or(Some(Why::Terminal));
                }
            }
            family.insert(unique, left);
            // Whoever has just ended stays on the list for one more look, for
            // the sake of its children.
            if terminal != Terminal::Gone {
                alive.insert(unique);
            }
            let unsure = terminal == Terminal::Unknown && !is_main;
            let came_from = if left.is_none() {
                self.proof(proc, is_main)
            } else {
                Vec::new()
            };
            match self.known.iter_mut().find(|k| k.ident.unique == unique) {
                Some(known) => {
                    (known.left, known.unsure) = (left, unsure);
                    // Later macOS may name launchd, so the first proof counts.
                    if known.came_from.is_empty() {
                        known.came_from = came_from;
                    }
                    // At first it may have been a copy of the shell that was
                    // just about to become something else.
                    let name = name(pid);
                    if !name.is_empty() {
                        known.name = name;
                    }
                }
                None => {
                    let creator = self.known.iter().find(|k| k.ident.unique == proc.parent);
                    let line = creator.map_or_else(Vec::new, |k| {
                        let mut line = k.line.clone();
                        line.push(proc.parent);
                        line
                    });
                    self.known.push(Known {
                        ident: proc.ident.clone(),
                        name: name(pid),
                        missed: 0,
                        left,
                        line,
                        came_from,
                        unsure,
                    });
                }
            }
        }
        self.leave_services(table, &alive, &hosts, clues);
        for known in &mut self.known {
            known.missed = if alive.contains(&known.ident.unique) {
                0
            } else {
                known.missed + 1
            };
        }
        self.known.retain(|k| k.missed < 2);
        self.known != before
    }

    /// Through whom a process that is proven has come out of the job. If that
    /// was read from a list of an older version, it may not reach back to the
    /// supervisor.
    fn proof(&self, proc: &Proc, is_main: bool) -> Vec<u64> {
        let supervisor = self.supervisor.as_ref().map(|s| s.unique);
        let main = self.main.as_ref().map(|m| m.unique);
        if is_main || Some(proc.parent) == supervisor {
            return supervisor.into_iter().collect();
        }
        let creator = self.known.iter().find(|k| k.ident.unique == proc.parent);
        let mut line = match creator {
            Some(creator) => creator.came_from.clone(),
            // It had ended before anybody looked, but its number was kept.
            None if Some(proc.parent) == main => supervisor.into_iter().collect(),
            // It was proven at an earlier look.
            None => return Vec::new(),
        };
        line.push(proc.parent);
        line
    }

    /// Some came out of the job, but others may depend on them by now.
    fn leave_services(
        &mut self,
        table: &[Proc],
        alive: &BTreeSet<u64>,
        hosts: &HashSet<u64>,
        clues: &dyn Clues,
    ) {
        let there = living_creators(table);
        let own_session = self.supervisor.as_ref().map(|s| s.pid);
        let main = self.main.as_ref().map(|m| m.unique);
        let mut left_alone = HashSet::new();
        // Parents come first in the table.
        for proc in table.iter().filter(|p| alive.contains(&p.ident.unique)) {
            let unique = proc.ident.unique;
            let Some(known) = self.known.iter_mut().find(|k| k.ident.unique == unique) else {
                continue;
            };
            // The command itself is what was submitted, nobody else's.
            if Some(unique) != main && !known.left.is_some_and(Why::is_final) {
                let detached = || {
                    let session = clues.session(proc.ident.pid);
                    !there.contains(&proc.parent) && session.is_some() && session != own_session
                };
                if hosts.contains(&unique) {
                    // A terminal closes when the process ends that opened it.
                    // Ending a `tmux` server closes all its windows.
                    known.left = Some(Why::HoldsTerminal);
                } else if left_alone.contains(&proc.parent)
                    || known.line.iter().any(|a| left_alone.contains(a))
                {
                    known.left = Some(Why::StartedByOne);
                } else if known.left.is_none() && !self.stopping && detached() {
                    known.left = Some(Why::Service);
                }
            }
            if known.left.is_some_and(Why::is_final) {
                left_alone.insert(unique);
            }
        }
    }

    /// Whom we may signal: only processes that provably came out of our
    /// supervisor. For each, we have seen who created it, and that one had
    /// been proven in the same way, up to the supervisor itself.
    ///
    /// Everything else that points to the job only means that something of it
    /// may still be there. Holding the lock proves nothing, any program can
    /// have that file open. Neither does the session, nor the marker, which
    /// services pass on that work for others.
    ///
    /// Some are left alone although they came out of the job, because others
    /// may depend on them: whatever is connected to a terminal, or keeps one
    /// open, as `tmux` does; services that the job was the first to need, such
    /// as a compile cache; and all that these have started.
    pub fn ours(&self) -> Ours {
        Ours {
            boot_id: self.boot_id.clone(),
            // Without a supervisor there is no proof of anything.
            since: self.supervisor.as_ref().map_or(u64::MAX, |s| s.unique),
            processes: self
                .known
                .iter()
                .filter(|k| k.left.is_none() && !k.unsure)
                .map(|k| &k.ident)
                .chain(&self.supervisor)
                .cloned()
                .collect(),
            coalitions: self.coalition.into_iter().collect(),
            came_from: self
                .known
                .iter()
                .filter(|k| !k.came_from.is_empty())
                .map(|k| (k.ident.unique, k.came_from.clone()))
                .chain(self.supervisor.iter().map(|s| (s.unique, Vec::new())))
                .collect(),
        }
    }

    /// The living ones that we may signal.
    pub fn living(&self) -> Vec<Ident> {
        self.known
            .iter()
            .filter(|k| k.missed == 0 && k.left.is_none() && !k.unsure)
            .map(|k| k.ident.clone())
            .collect()
    }

    /// Which of those was started by which other one.
    pub fn creators(&self) -> HashMap<u64, u64> {
        let line = |k: &Known| k.line.last().map(|&creator| (k.ident.unique, creator));
        self.known.iter().filter_map(line).collect()
    }

    /// The living ones that we may not signal, and why.
    pub fn left_alone(&self) -> Vec<LeftAlone> {
        self.known
            .iter()
            .filter(|k| k.missed == 0)
            .filter_map(|k| {
                let why = k.left.map(Why::text).or(k.unsure.then_some(UNSURE))?;
                let creator = k.line.last().and_then(|&c| {
                    let creator = self.known.iter().find(|k| k.ident.unique == c)?;
                    (creator.missed == 0 && creator.left.is_some()).then_some(c)
                });
                Some(LeftAlone {
                    ident: k.ident.clone(),
                    name: k.name.clone(),
                    why: why.to_owned(),
                    came_with: creator,
                    may_be_anybodys: false,
                })
            })
            .collect()
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping
    }

    /// The last look before we end the run. Whoever is on its own by now has
    /// detached itself. After this look it may be because of us.
    pub fn look_before_stopping(&mut self, markers: &mut Markers) -> io::Result<bool> {
        let changed = self.look_now(markers)?;
        Ok(changed | !std::mem::replace(&mut self.stopping, true))
    }

    /// Look at the machine right now, without relying on anything remembered
    /// about processes that are not on the list. Returns whether it changed.
    pub fn look_now(&mut self, markers: &mut Markers) -> io::Result<bool> {
        let mut changed = false;
        // The table is not a snapshot. If someone ended meanwhile, look once
        // more, in case it left a child behind that was not in the table yet.
        for _ in 0..2 {
            let table = all()?;
            changed |= self.update(&table, markers);
            markers.keep_only(&table);
            // Those that have ended since the table was read count as well.
            if self
                .known
                .iter()
                .all(|k| k.missed == 0 && is_alive(&k.ident))
            {
                break;
            }
        }
        Ok(changed)
    }
}

const LAUNCHD: u64 = 1;

/// Everyone who can still say of a process: I have created it. Once a creator
/// has ended, macOS may name launchd instead, which is always there.
fn living_creators(table: &[Proc]) -> HashSet<u64> {
    let all = table.iter().map(|p| p.ident.unique);
    all.filter(|&unique| unique != LAUNCHD).collect()
}

/// Finds out what a process has open for writing, see `open::ask`.
type Ask<'a> = dyn Fn(&Ident) -> io::Result<open::Answer> + 'a;

/// If macOS has not said so often what a process has open, nobody asks again.
const MAX_STUCK: u32 = 3;
/// So long the lists may wait for answers in one round. The rest has its turn
/// in the next one.
const ROUND: Duration = Duration::from_secs(1);

/// What is known about whose a stray is.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Found {
    /// Once that is known, it stays true.
    owner: Option<JobId>,
    /// Otherwise: in which version of the process nothing has shown that it is
    /// from one of these.
    version: i32,
    not_from: Vec<JobId>,
    /// So many times there was no answer.
    stuck: u32,
}

/// By the unique id of the stray.
type Owners = HashMap<u64, Found>;

/// Processes that some job has started without anybody noticing: they are in
/// our group, whoever created them is gone, and no list has them. They may
/// have come out of any run that is older than they are, unless something shows
/// which one it was.
///
/// Returns those that nobody has asked about yet.
fn assign_strays(
    runs: &mut BTreeMap<JobId, Roster>,
    table: &[Proc],
    clues: &mut dyn Clues,
    scheduler: u64,
    owners: &mut Owners,
) -> Vec<Proc> {
    // One that has just been handed over may have started something before
    // anybody knows when it began itself.
    let all_known = runs.values().all(|r| r.supervisor.is_some());
    let mut there = living_creators(table);
    let mut claimed: HashSet<u64> = HashSet::from([scheduler]);
    for roster in runs.values() {
        claimed.extend(roster.known.iter().map(|k| k.ident.unique));
        let founders = roster.supervisor.iter().chain(&roster.main);
        claimed.extend(founders.map(|f| f.unique));
    }
    let since = |r: &Roster| r.supervisor.as_ref().map_or(u64::MAX, |s| s.unique);
    let oldest = runs.values().map(since).min().unwrap_or(u64::MAX);
    let mut strays = Vec::new();
    let mut unknown = Vec::new();
    // Oldest first, so whoever has created one of them has had its turn.
    for proc in table {
        let unique = proc.ident.unique;
        if unique <= oldest || there.contains(&proc.parent) || claimed.contains(&unique) {
            continue;
        }
        let Some(group) = clues.coalition(proc.ident.pid) else {
            continue;
        };
        let may_be_from = |r: &Roster| {
            r.coalition == Some(group) && unique > since(r) && !r.outside.contains(&unique)
        };
        let from = runs.iter().filter(|(_, r)| may_be_from(r));
        let from: Vec<JobId> = from.map(|(&job, _)| job).collect();
        if from.is_empty() {
            continue;
        }
        let is_on_call = clues.is_on_call(proc);
        let mut of = None;
        if is_on_call {
            // It is not named, so it cannot stand for what it has started.
            there.remove(&unique);
        } else {
            let found = owners.entry(unique).or_default();
            if let ([only], true, None) = (&from[..], all_known, found.owner) {
                // An older run that is looked at again later had nothing left
                // when it ended, so it cannot have been that one.
                found.owner = Some(*only);
            }
            of = found.owner.filter(|job| from.contains(job));
            let asked = |job| found.version == proc.version && found.not_from.contains(job);
            if found.owner.is_none() && !from.iter().all(asked) {
                unknown.push(proc.clone());
            }
        }
        let who = LeftAlone {
            ident: proc.ident.clone(),
            name: name(proc.ident.pid),
            why: Why::SomeJob.text().to_owned(),
            came_with: None,
            may_be_anybodys: of.is_none(),
        };
        let from = of.map_or(from, |job| vec![job]);
        strays.push((from, is_on_call, who));
    }
    for (job, roster) in runs.iter_mut() {
        let own = strays.iter().filter(|(from, ..)| from.contains(job));
        let (on_call, others): (Vec<_>, _) = own.partition(|(_, is_on_call, _)| *is_on_call);
        let list = |of: Vec<&(_, _, LeftAlone)>| of.into_iter().map(|s| s.2.clone()).collect();
        (roster.on_call, roster.strays) = (list(on_call), list(others));
    }
    unknown
}

/// The job whose lock or output is among these files. If there are two, nothing
/// is certain.
fn owner(open: &[FileId], files: &[(JobId, Vec<FileId>)]) -> Option<JobId> {
    let mut owners = files
        .iter()
        .filter(|(_, own)| own.iter().any(|file| open.contains(file)));
    let owner = owners.next().filter(|_| owners.next().is_none());
    owner.map(|(job, _)| *job)
}

/// The lists of all runs being followed, shared between the scheduler and the
/// thread that refreshes them every second.
#[derive(Default)]
pub struct Rosters {
    runs: Mutex<BTreeMap<JobId, Roster>>,
    changed: Condvar,
    /// Whoever saves a list holds this. In it are those that could not be
    /// saved.
    saving: Mutex<BTreeSet<JobId>>,
    /// Only taken by whoever has `runs`, or nothing else. Never held while
    /// somebody finds out what a process has open.
    owners: Mutex<Owners>,
    /// The unique id of the scheduler, if it has a group of its own. Then all
    /// that is in the group has come out of a job. If somebody has started it
    /// by hand, everything else from the same terminal is in there too.
    scheduler: Option<u64>,
}

impl Rosters {
    pub fn new(scheduler: Option<u64>) -> Self {
        Rosters {
            scheduler,
            ..Rosters::default()
        }
    }

    fn runs(&self) -> MutexGuard<'_, BTreeMap<JobId, Roster>> {
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The unique ids of everything that has come out of jobs, whether we would
    /// stop it or not.
    pub fn everybody(&self) -> HashSet<u64> {
        let runs = self.runs();
        let known = runs.values().flat_map(|r| {
            let own = r.known.iter().map(|k| k.ident.unique);
            let strays = r.strays.iter().chain(&r.on_call);
            let strays = strays.map(|l| l.ident.unique);
            own.chain(strays)
                .chain(r.supervisor.iter().map(|s| s.unique))
        });
        known.collect()
    }

    /// Sleep until there is something to follow. Without jobs nothing is read.
    pub fn wait_for_work(&self) {
        let mut runs = self.runs();
        while runs.is_empty() {
            runs = self
                .changed
                .wait(runs)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn owners(&self) -> MutexGuard<'_, Owners> {
        self.owners.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Refresh every list from one look at the machine, and save those that
    /// changed. Then find out whose the strays are: `ask` says what they
    /// have open for writing.
    pub fn refresh(&self, home: &Home, markers: &mut Markers, ask: &Ask<'_>) -> io::Result<()> {
        let mut changed = Vec::new();
        let mut unknown = Vec::new();
        let mut runs = self.runs();
        // Not before the lists are ours, or it could be old by then.
        let table = all()?;
        for (job, roster) in runs.iter_mut() {
            if roster.update(&table, markers) {
                changed.push(*job);
            }
        }
        if let Some(scheduler) = self.scheduler {
            let mut owners = self.owners();
            owners.retain(|unique, _| table.iter().any(|p| p.ident.unique == *unique));
            unknown = assign_strays(&mut runs, &table, markers, scheduler, &mut owners);
            // So whoever never gets an answer does not keep the others from it.
            unknown.sort_by_key(|p| owners.get(&p.ident.unique).map_or(0, |f| f.stuck));
        }
        let known: Vec<_> = runs.iter().map(|(&job, r)| (job, r.n)).collect();
        drop(runs);
        markers.keep_only(&table);
        changed.extend(self.unsaved().iter());
        for job in changed {
            // The list is a help for later. Until it can be saved, the copy in
            // memory serves.
            let _ = self.save(home, job);
        }
        if unknown.is_empty() {
            return Ok(());
        }
        let files: Vec<_> = known
            .into_iter()
            .map(|(job, n)| (job, open::handed_on(&home.job(job), n)))
            .collect();
        let begun = Instant::now();
        for proc in unknown {
            let answer = ask(&proc.ident)?;
            let mut owners = self.owners();
            let found = owners.entry(proc.ident.unique).or_default();
            // What has been seen counts, even if that was not all.
            found.owner = found.owner.or(owner(&answer.files, &files));
            found.stuck += u32::from(!answer.is_all);
            if answer.is_all || found.stuck >= MAX_STUCK {
                found.version = proc.version;
                found.not_from = files.iter().map(|(job, _)| *job).collect();
            }
            if begun.elapsed() >= ROUND {
                break;
            }
        }
        Ok(())
    }

    /// Always saves the latest list, whoever comes first.
    fn save(&self, home: &Home, job: JobId) -> io::Result<()> {
        let mut unsaved = self.unsaved();
        unsaved.remove(&job);
        let Some(roster) = self.runs().get(&job).cloned() else {
            return Ok(());
        };
        let saved = disk::to_sealed_json(&roster)
            .and_then(|list| disk::replace(&home.job(job).procs(), &list));
        if saved.is_err() {
            unsaved.insert(job);
        }
        saved
    }

    fn unsaved(&self) -> MutexGuard<'_, BTreeSet<JobId>> {
        self.saving.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub struct MacProcesses {
    home: Home,
    ledger_id: String,
    boot_id: String,
    rosters: Arc<Rosters>,
    markers: Markers,
}

impl MacProcesses {
    pub fn new(home: Home, ledger_id: &str, boot_id: &str, rosters: Arc<Rosters>) -> Self {
        MacProcesses {
            home,
            ledger_id: ledger_id.to_owned(),
            boot_id: boot_id.to_owned(),
            rosters,
            markers: Markers::default(),
        }
    }

    fn load(&self, job: JobId, n: u32) -> Roster {
        let saved = disk::read_sealed_json::<Roster>(&self.home.job(job).procs());
        let mut roster = match saved {
            Ok(Paper::Read(saved)) if saved.n == n && saved.boot_id == self.boot_id => saved,
            _ => Roster::new(n, &self.boot_id, marker_value(&self.ledger_id, job, n)),
        };
        self.complete(&mut roster, job);
        roster
    }

    /// Whether anybody is still there of those that run `n` had when its list
    /// was saved last. Quick, but not the last word.
    pub fn somebody_is_left(&self, job: JobId, n: u32) -> bool {
        let path = self.home.job(job).procs();
        let Ok(Paper::Read(saved)) = disk::read_sealed_json::<Roster>(&path) else {
            return false;
        };
        let same = saved.n == n && saved.boot_id == self.boot_id;
        same && saved.known.iter().any(|k| is_alive(&k.ident))
    }

    /// Add what the supervisor has written down since.
    fn complete(&self, roster: &mut Roster, job: JobId) {
        let dir = self.home.job(job);
        if (roster.supervisor.is_none() || roster.coalition.is_none())
            && let Ok(Paper::Read(paper)) =
                disk::read_sealed_json::<StartPaper>(&dir.start(roster.n))
            && paper.boot_id == self.boot_id
        {
            roster.supervisor = Some(paper.supervisor);
            roster.coalition = paper.coalition;
            roster.searched = false;
        }
        if roster.main.is_none()
            && let Ok(Paper::Read(main)) = disk::read_sealed_json(&dir.main(roster.n))
        {
            roster.main = Some(main);
            roster.searched = false;
        }
    }
}

pub fn marker_value(ledger_id: &str, job: JobId, n: u32) -> String {
    format!("{ledger_id}:{job}:{n}")
}

impl Processes for MacProcesses {
    fn follow(&mut self, runs: &[(JobId, u32)]) {
        let new = runs.iter().map(|&(job, n)| (job, self.load(job, n)));
        let new: Vec<_> = new.collect();
        // All of them at once, or somebody could look in between.
        self.rosters.runs().extend(new);
        self.rosters.changed.notify_all();
    }

    fn look(&mut self, job: JobId, n: u32, supervisor: Option<&Ident>) -> io::Result<Presence> {
        let lock_path = self.home.job(job).lock();
        let lock_held = lock::is_held(&lock_path)?;
        let rosters = self.rosters.clone();
        let mut runs = rosters.runs();
        if runs.get(&job).is_none_or(|r| r.n != n) {
            runs.insert(job, self.load(job, n));
            rosters.changed.notify_all();
        }
        let roster = runs.get_mut(&job).expect("just inserted");
        self.complete(roster, job);
        if roster.supervisor.is_none() {
            roster.supervisor = supervisor.cloned();
        }
        let supervisor = roster.supervisor.clone().filter(is_alive);
        // Normally the list is refreshed once a second, and that is enough.
        let mut changed = false;
        let mut others = Vec::new();
        let decisive = !lock_held || supervisor.is_none() || !roster.searched;
        if decisive {
            changed = roster.look_now(&mut self.markers)?;
        }
        // Whoever has ended since a decisive look still counts. It may have
        // left a child behind, so somebody has to look again.
        let there = |who: &Ident| decisive || is_alive(who);
        let mut presence = Presence {
            lock_held,
            supervisor,
            members: roster.living().into_iter().filter(there).collect(),
            creators: roster.creators(),
            left_alone: roster.left_alone(),
            strays: Vec::new(),
        };
        presence.left_alone.retain(|l| there(&l.ident));
        if let Some(scheduler) = rosters.scheduler {
            if decisive {
                // What the others can explain is not a stray.
                let table = all()?;
                for (other, roster) in runs.iter_mut().filter(|(other, _)| **other != job) {
                    if roster.update(&table, &mut self.markers) {
                        others.push(*other);
                    }
                }
                let mut owners = rosters.owners();
                assign_strays(&mut runs, &table, &mut self.markers, scheduler, &mut owners);
            }
            presence.strays.clone_from(&runs[&job].strays);
            presence.strays.retain(|l| is_alive(&l.ident));
        }
        drop(runs);
        for job in others.into_iter().chain(changed.then_some(job)) {
            let _ = rosters.save(&self.home, job);
        }
        Ok(presence)
    }

    fn remaining(&mut self, job: JobId, n: u32) -> io::Result<Presence> {
        let there = |who: &Ident| is_alive(who);
        let listed = self.rosters.runs().get(&job).filter(|r| r.n == n).map(|r| {
            let mut presence = Presence {
                members: r.living().into_iter().filter(there).collect(),
                left_alone: r.left_alone(),
                strays: r.strays.clone(),
                ..Presence::default()
            };
            presence.left_alone.retain(|l| there(&l.ident));
            presence.strays.retain(|l| there(&l.ident));
            presence
        });
        match listed.filter(|p| !p.is_empty()) {
            Some(presence) => Ok(Presence {
                lock_held: lock::is_held(&self.home.job(job).lock())?,
                ..presence
            }),
            None => self.look(job, n, None),
        }
    }

    fn name(&self, who: &Ident) -> String {
        name(who.pid)
    }

    fn usage(&mut self, job: JobId, n: u32, closer_mb: u64) -> Usage {
        let mut usage = Usage {
            complete: true,
            ..Usage::default()
        };
        let (members, others) = match self.rosters.runs().get(&job).filter(|r| r.n == n) {
            Some(r) => {
                let others = [&r.left_alone()[..], &r.strays, &r.on_call].concat();
                (r.living(), others)
            }
            None => return Usage::default(),
        };
        let mut read = |who: &Ident| {
            // Whoever has ended meanwhile uses nothing, and is not missing.
            let bytes = footprints(who.pid).filter(|_| is_alive(who));
            usage.complete &= bytes.is_some() || !is_alive(who);
            bytes.unwrap_or_default()
        };
        let mut once = 0;
        let mut own: Vec<(i32, u64)> = Vec::new();
        for who in &members {
            let (bytes, most) = read(who);
            own.push((who.pid, bytes));
            once = most.max(once);
        }
        let mut own_sum: u64 = own.iter().map(|(_, bytes)| bytes).sum();
        if own_sum.div_ceil(1 << 20) > closer_mb {
            own_sum -= shared::counted_twice(&own);
        }
        // Rounded up, so that a small one does not seem to take nothing.
        let others = others
            .iter()
            .map(|l| (l.ident.unique, read(&l.ident).0.div_ceil(1 << 20)))
            .collect();
        (usage.mb, usage.others) = (own_sum.div_ceil(1 << 20), others);
        usage.once_mb = once.div_ceil(1 << 20);
        usage
    }

    fn signal(&mut self, job: JobId, n: u32, who: &Ident, number: i32) -> io::Result<()> {
        let rosters = self.rosters.clone();
        let mut runs = rosters.runs();
        if runs.get(&job).is_none_or(|r| r.n != n) {
            runs.insert(job, self.load(job, n));
        }
        let roster = runs.get_mut(&job).expect("just inserted");
        let mut changed = false;
        if !roster.stopping {
            changed = roster.look_before_stopping(&mut self.markers)?;
        }
        let ours = roster.ours();
        drop(runs);
        if changed {
            let _ = rosters.save(&self.home, job);
        }
        match signal::send(
            &ours,
            who,
            number,
            &format!("job {job}, run {n}"),
            &self.home.signal_log(),
        ) {
            Outcome::Refused(why) => Err(io::Error::other(why)),
            Outcome::Sent | Outcome::Gone => Ok(()),
        }
    }

    fn forget(&mut self, job: JobId) {
        self.rosters.runs().remove(&job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(unique: u64, parent: u64) -> Proc {
        Proc {
            ident: Ident {
                pid: pid(unique),
                unique,
            },
            parent,
            version: 0,
            parent_version: 0,
        }
    }

    /// Everything is in group 7 and nobody has a terminal, unless it says so.
    #[derive(Default)]
    struct Told {
        markers: HashMap<u64, &'static str>,
        sessions: HashMap<i32, i32>,
        coalitions: HashMap<i32, u64>,
        terminals: HashSet<i32>,
        gone: HashSet<i32>,
        unknown: HashSet<i32>,
        /// By their unique ids, as all that follows.
        on_call: HashSet<u64>,
    }

    impl Clues for Told {
        fn marker(&mut self, proc: &Proc) -> Option<String> {
            self.markers.get(&proc.ident.unique).map(|&m| m.to_owned())
        }
        fn session(&self, pid: i32) -> Option<i32> {
            self.sessions.get(&pid).copied()
        }
        fn coalition(&self, pid: i32) -> Option<u64> {
            Some(*self.coalitions.get(&pid).unwrap_or(&7))
        }
        fn terminal(&self, who: &Ident) -> Terminal {
            if self.terminals.contains(&who.pid) {
                Terminal::Yes
            } else if self.gone.contains(&who.pid) {
                Terminal::Gone
            } else if self.unknown.contains(&who.pid) {
                Terminal::Unknown
            } else {
                Terminal::No
            }
        }
        fn is_on_call(&mut self, proc: &Proc) -> bool {
            self.on_call.contains(&proc.ident.unique)
        }
    }

    fn pid(unique: u64) -> i32 {
        unique as i32 + 100_000
    }

    fn roster() -> Roster {
        let supervisor = proc(10, 1).ident;
        Roster::new(1, "boot", "L:1:1".into()).supervised_by(supervisor, Some(7))
    }

    /// `launchd` is there as well, as it always is.
    fn see(roster: &mut Roster, table: &[Proc], told: &mut Told) -> bool {
        roster.update(&[&[proc(1, 0)], table].concat(), told)
    }

    fn uniques(roster: &Roster) -> Vec<u64> {
        roster.living().iter().map(|i| i.unique).collect()
    }

    #[test]
    fn finds_whole_families_and_leaves_strangers_alone() {
        let mut r = roster();
        let table = [
            proc(5, 1),
            proc(10, 1),
            proc(11, 10),
            proc(12, 11),
            proc(13, 5),
        ];
        assert!(see(&mut r, &table, &mut Told::default()));
        assert_eq!(uniques(&r), [11, 12]);
    }

    #[test]
    fn follows_children_whose_parent_is_gone() {
        let nothing = &mut Told::default();
        let mut r = roster();
        see(&mut r, &[proc(10, 1), proc(11, 10)], nothing);
        // 11 created 14 and ended, all since the last look.
        see(&mut r, &[proc(10, 1), proc(14, 11)], nothing);
        assert_eq!(uniques(&r), [14]);
        // Even if 14 was missed once, 11 is still remembered.
        let mut late = roster();
        see(&mut late, &[proc(10, 1), proc(11, 10)], nothing);
        see(&mut late, &[proc(10, 1)], nothing);
        see(&mut late, &[proc(10, 1), proc(14, 11)], nothing);
        assert_eq!(uniques(&late), [14]);
    }

    #[test]
    fn the_proof_stays_when_macos_no_longer_names_the_creator() {
        let nothing = &mut Told::default();
        let mut r = roster();
        see(&mut r, &[proc(10, 1), proc(11, 10), proc(12, 11)], nothing);
        // 11 has ended, and 12 has started another one before it was told.
        for _ in 0..3 {
            see(&mut r, &[proc(12, 1), proc(13, 12), proc(14, 1)], nothing);
        }
        assert_eq!(uniques(&r), [12, 13], "nobody has seen who created 14");
        let ours = r.ours();
        let proof = |unique| ours.came_from.get(&unique).cloned();
        assert_eq!(proof(10), Some(vec![]));
        assert_eq!(proof(12), Some(vec![10, 11]));
        assert_eq!(proof(13), Some(vec![10, 11, 12]));
        assert_eq!(proof(14), None);
        // Neither does it get lost on the disk, or on the way to the supervisor.
        let saved: Roster = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
        let mut late = roster();
        late.learn(&saved);
        assert_eq!(late.ours().came_from, ours.came_from);
        // An older version has saved no proof. Its list counts all the same.
        let mut old = serde_json::to_value(&r).unwrap();
        for known in old["known"].as_array_mut().unwrap() {
            known.as_object_mut().unwrap().remove("came_from").unwrap();
        }
        let old: Roster = serde_json::from_value(old).unwrap();
        assert_eq!(old.ours().processes, ours.processes);
        assert_eq!(old.ours().came_from.len(), 1, "only the supervisor");
    }

    #[test]
    fn children_of_a_command_that_was_never_seen_are_found() {
        let mut r = roster();
        r.set_main(proc(11, 10).ident);
        for _ in 0..3 {
            see(&mut r, &[proc(20, 11), proc(21, 5)], &mut Told::default());
            assert_eq!(uniques(&r), [20]);
            assert_eq!(r.ours().came_from[&20], [10, 11]);
        }
        // One step further there is only the session, which is no proof.
        let mut told = Told {
            sessions: [(pid(30), pid(10)), (pid(31), pid(31))].into(),
            ..Told::default()
        };
        let mut r = roster();
        see(&mut r, &[proc(30, 25), proc(31, 25)], &mut told);
        assert_eq!((uniques(&r), r.left_alone().len()), (vec![], 1));
        // Unless the number of the supervisor belongs to someone else by now.
        let mut again = proc(40, 1);
        again.ident.pid = pid(10);
        let mut r = roster();
        see(&mut r, &[proc(30, 25), again], &mut told);
        assert!(uniques(&r).is_empty() && r.left_alone().is_empty());
    }

    #[test]
    fn neither_the_supervisor_nor_anything_older_is_a_member() {
        let mut r = roster();
        let mut told = Told {
            markers: [(10, "L:1:1"), (9, "L:1:1")].into(),
            ..Told::default()
        };
        see(&mut r, &[proc(9, 1), proc(10, 1)], &mut told);
        assert!(uniques(&r).is_empty());
    }

    #[test]
    fn only_an_exact_marker_counts() {
        for (marker, ours) in [
            ("L:1:1", true),
            ("L:1:11", false),
            ("M:1:1", false),
            ("L:1:2", false),
        ] {
            let mut r = roster();
            let mut told = Told {
                markers: [(20, marker)].into(),
                ..Told::default()
            };
            see(&mut r, &[proc(20, 1)], &mut told);
            assert!(uniques(&r).is_empty());
            assert_eq!(!r.left_alone().is_empty(), ours, "{marker}");
        }
    }

    #[test]
    fn an_app_that_a_job_opened_is_not_ours() {
        // `open` hands its environment on, so the app has our marker. But
        // launchd creates it, in a group of its own. Later it has children.
        let mut told = Told {
            markers: [(20, "L:1:1"), (21, "L:1:1")].into(),
            coalitions: [(pid(20), 8), (pid(21), 8), (pid(22), 8)].into(),
            ..Told::default()
        };
        let mut r = roster();
        let table = [proc(11, 10), proc(20, 1), proc(21, 20), proc(22, 20)];
        see(&mut r, &table, &mut told);
        assert_eq!(uniques(&r), [11]);
        assert_eq!(r.left_alone().len(), 0);
        let ours = r.ours().processes;
        assert_eq!(ours, [proc(10, 1).ident, proc(11, 10).ident].into());
    }

    #[test]
    fn a_wrong_id_on_the_list_does_not_adopt_a_family() {
        let mut r = roster();
        r.known.push(Known {
            ident: proc(20, 1).ident,
            name: "wrong".into(),
            missed: 0,
            left: None,
            line: Vec::new(),
            came_from: Vec::new(),
            unsure: false,
        });
        let mut told = Told {
            coalitions: [(pid(20), 8), (pid(21), 8)].into(),
            ..Told::default()
        };
        see(&mut r, &[proc(20, 1), proc(21, 20)], &mut told);
        assert!(uniques(&r).is_empty());
    }

    fn reasons(roster: &Roster) -> Vec<(u64, &'static str)> {
        let short = |why: &str| {
            [
                Why::NotProven,
                Why::Terminal,
                Why::HoldsTerminal,
                Why::Service,
            ]
            .into_iter()
            .zip(["not proven", "terminal", "holds one", "service"])
            .find(|(reason, _)| reason.text() == why)
            .map_or("started by one", |(_, short)| short)
        };
        let left = roster.left_alone();
        left.iter()
            .map(|l| (l.ident.unique, short(&l.why)))
            .collect()
    }

    #[test]
    fn whoever_sits_at_a_terminal_is_left_alone() {
        // 12 is a server that opened a terminal for somebody: shell 13, which
        // started 14 and, without a terminal, 15.
        let mut told = Told {
            terminals: [pid(13), pid(14)].into(),
            ..Told::default()
        };
        let mut r = roster();
        r.set_main(proc(11, 10).ident);
        // Before it had opened one, the server had a helper, 16.
        let start = [proc(11, 10), proc(12, 11), proc(16, 12)];
        see(&mut r, &start, &mut Told::default());
        assert_eq!(uniques(&r), [11, 12, 16]);
        let table = [
            proc(11, 10),
            proc(12, 11),
            proc(13, 12),
            proc(14, 13),
            proc(15, 13),
            proc(16, 12),
        ];
        see(&mut r, &table, &mut told);
        // Ending the server would close the terminal.
        assert_eq!(uniques(&r), [11]);
        let mut left = reasons(&r);
        left.sort_unstable();
        assert_eq!(
            left,
            [
                (12, "holds one"),
                (13, "terminal"),
                (14, "started by one"),
                (15, "started by one"),
                (16, "started by one"),
            ]
        );
        // Still so when the shell is gone and nobody has a terminal any more.
        see(&mut r, &[proc(12, 11), proc(15, 13)], &mut Told::default());
        assert!(uniques(&r).is_empty());
        assert_eq!(r.left_alone().len(), 2);
        assert!(!r.ours().processes.contains(&proc(15, 13).ident));
    }

    #[test]
    fn the_command_itself_may_open_a_terminal_and_is_still_ours() {
        let mut told = Told {
            terminals: [pid(12)].into(),
            ..Told::default()
        };
        let mut r = roster();
        r.set_main(proc(11, 10).ident);
        see(
            &mut r,
            &[proc(11, 10), proc(12, 11), proc(13, 11)],
            &mut told,
        );
        assert_eq!(uniques(&r), [11, 13]);
    }

    #[test]
    fn looking_like_a_part_of_the_job_is_no_proof() {
        // 20 has our marker, 30 is in our session, 31 was started by 30.
        let mut told = Told {
            markers: [(20, "L:1:1")].into(),
            sessions: [(pid(30), pid(10))].into(),
            ..Told::default()
        };
        let mut r = roster();
        see(&mut r, &[proc(20, 1), proc(30, 1), proc(31, 30)], &mut told);
        assert!(uniques(&r).is_empty());
        let not_proven = [(20, "not proven"), (30, "not proven"), (31, "not proven")];
        assert_eq!(reasons(&r), not_proven, "but they count as there");
        let only_the_supervisor = [proc(10, 1).ident].into();
        assert_eq!(r.ours().processes, only_the_supervisor);
        // The proof turns up: the command, which we did not know before.
        r.set_main(proc(30, 1).ident);
        see(&mut r, &[proc(20, 1), proc(30, 1), proc(31, 30)], &mut told);
        assert_eq!(uniques(&r), [30, 31]);
        assert_eq!(reasons(&r), [(20, "not proven")]);
    }

    #[test]
    fn what_was_seen_in_time_stays_proven_when_macos_forgets_it() {
        let mut r = roster();
        let nothing = &mut Told::default();
        see(&mut r, &[proc(11, 10), proc(12, 11)], nothing);
        // 11 has ended, and now launchd counts as the creator of 12.
        for _ in 0..3 {
            see(&mut r, &[proc(12, 1)], nothing);
            assert_eq!(uniques(&r), [12]);
        }
    }

    #[test]
    fn a_service_that_detached_itself_is_left_alone() {
        // 12 only starts the service, 13, in a session of its own, and ends.
        // 14 works for the service. 15 is in our session: just a leftover.
        // 16 has a session of its own too, but its parent still takes care.
        let all = [
            proc(11, 10),
            proc(12, 11),
            proc(13, 12),
            proc(14, 13),
            proc(15, 12),
            proc(16, 11),
        ];
        // Once 12 has ended, macOS may name launchd instead, or not.
        for creator in [12, 1] {
            let mut told = Told {
                sessions: [
                    (pid(11), pid(10)),
                    (pid(13), pid(13)),
                    (pid(14), pid(13)),
                    (pid(15), pid(10)),
                    (pid(16), pid(16)),
                ]
                .into(),
                ..Told::default()
            };
            let mut r = roster();
            r.set_main(proc(11, 10).ident);
            see(&mut r, &all, &mut told);
            assert_eq!(uniques(&r), [11, 12, 13, 14, 15, 16]);
            let without_12 = [
                proc(11, 10),
                proc(13, creator),
                proc(14, 13),
                proc(15, creator),
                proc(16, 11),
            ];
            see(&mut r, &without_12, &mut told);
            assert_eq!(uniques(&r), [11, 15, 16], "{creator}");
            assert_eq!(reasons(&r), [(13, "service"), (14, "started by one")]);
            // Now the job is stopped. That 16 is alone after this is our doing.
            r.stopping = true;
            see(&mut r, &[proc(13, 1), proc(16, 1)], &mut told);
            assert_eq!(uniques(&r), [16]);
            assert_eq!(reasons(&r), [(13, "service")]);
        }
    }

    #[test]
    fn the_command_is_known_before_its_file_is_there() {
        // It opens a terminal for its child, and is still what was submitted.
        let mut told = Told {
            terminals: [pid(12)].into(),
            ..Told::default()
        };
        let mut r = roster();
        see(&mut r, &[proc(11, 10), proc(12, 11)], &mut told);
        assert_eq!(r.main, Some(proc(11, 10).ident));
        assert_eq!(uniques(&r), [11]);
        assert_eq!(reasons(&r), [(12, "terminal")]);
        // Whatever somebody else has concluded about it.
        r.known[0].left = Some(Why::HoldsTerminal);
        see(&mut r, &[proc(11, 10), proc(12, 11)], &mut told);
        assert_eq!(uniques(&r), [11]);
    }

    #[test]
    fn helpers_of_a_terminal_are_left_alone_after_a_gap() {
        // 12 starts a helper, 14, through a shell, 13, that ends. Later it
        // opens a terminal for somebody.
        let mut told = Told::default();
        let mut r = roster();
        let start = [proc(11, 10), proc(12, 11), proc(13, 12), proc(14, 13)];
        see(&mut r, &start, &mut told);
        assert_eq!(uniques(&r), [11, 12, 13, 14]);
        told.terminals = [pid(15)].into();
        for _ in 0..3 {
            let later = [proc(11, 10), proc(12, 11), proc(14, 1), proc(15, 12)];
            see(&mut r, &later, &mut told);
            assert_eq!(uniques(&r), [11]);
        }
    }

    #[test]
    fn whoever_worked_for_us_before_we_came_is_not_a_part_of_us() {
        // 5 is a service that an earlier job has started, in the same group.
        // It starts 12 on our behalf, with our marker, and 12 starts 13.
        let mut told = Told {
            markers: [(12, "L:1:1"), (13, "L:1:1")].into(),
            ..Told::default()
        };
        let mut r = roster();
        let table = [proc(5, 1), proc(11, 10), proc(12, 5), proc(13, 12)];
        see(&mut r, &table, &mut told);
        assert_eq!((uniques(&r), r.left_alone().len()), (vec![11], 0));
        // This holds after the service has ended, although nothing shows it.
        see(&mut r, &[proc(11, 10), proc(12, 1), proc(13, 1)], &mut told);
        assert_eq!((uniques(&r), r.left_alone().len()), (vec![11], 0));
    }

    /// Two runs that overlap, with supervisors 10 and 20. The scheduler is 4.
    /// Also returns whom nobody has asked about yet.
    fn two_runs(
        table: &[Proc],
        told: &mut Told,
        owners: &mut Owners,
    ) -> (BTreeMap<JobId, Roster>, Vec<u64>) {
        let second =
            Roster::new(1, "boot", "L:2:1".into()).supervised_by(proc(20, 4).ident, Some(7));
        let mut runs = BTreeMap::from([(1, roster()), (2, second)]);
        let mut all = vec![proc(1, 0), proc(4, 1), proc(10, 4), proc(11, 10)];
        all.extend([proc(20, 4), proc(21, 20)]);
        all.extend_from_slice(table);
        all.sort_by_key(|p| p.ident.unique);
        for roster in runs.values_mut() {
            roster.update(&all, told);
        }
        let unknown = assign_strays(&mut runs, &all, told, 4, owners);
        (runs, unknown.iter().map(|p| p.ident.unique).collect())
    }

    fn listed(list: &[LeftAlone]) -> Vec<u64> {
        list.iter().map(|l| l.ident.unique).collect()
    }

    /// Whom the two runs name, and of those the ones that may be anybody's.
    fn strays(runs: &BTreeMap<JobId, Roster>) -> [(Vec<u64>, Vec<u64>); 2] {
        [1, 2].map(|job| {
            let all = &runs[&job].strays;
            let unclear = all.iter().filter(|l| l.may_be_anybodys).cloned();
            (listed(all), listed(&unclear.collect::<Vec<_>>()))
        })
    }

    #[test]
    fn what_no_job_can_explain_is_named_by_all_that_it_may_come_from() {
        let mut told = Told {
            coalitions: [(pid(33), 8)].into(),
            ..Told::default()
        };
        let table = [
            proc(3, 1),   // older than both
            proc(15, 1),  // only the first one was there by then
            proc(30, 25), // its creator is unknown
            proc(31, 30), // and this one belongs to it
            proc(32, 21),
            proc(33, 1), // an app that somebody has opened
        ];
        let (runs, unknown) = two_runs(&table, &mut told, &mut Owners::new());
        assert_eq!(
            strays(&runs),
            [(vec![15, 30], vec![30]), (vec![30], vec![30])]
        );
        assert_eq!(unknown, [30]);
        for roster in runs.values() {
            let ours = roster.ours().processes;
            assert!(!ours.contains(&proc(15, 1).ident) && !ours.contains(&proc(30, 25).ident));
        }
    }

    #[test]
    fn a_service_of_macos_is_not_a_part_of_any_job() {
        // 30 and 31 have come up on demand, 32 only looks like it.
        let mut told = Told {
            on_call: [30, 31].into(),
            ..Told::default()
        };
        let table = [proc(30, 1), proc(31, 1), proc(32, 1)];
        let (mut runs, unknown) = two_runs(&table, &mut told, &mut Owners::new());
        let both = (vec![32], vec![32]);
        assert_eq!(strays(&runs), [both.clone(), both]);
        assert_eq!(unknown, [32]);
        for roster in runs.values_mut() {
            // What it uses still counts, and it is not one of the programs
            // that have nothing to do with us.
            assert_eq!(listed(&roster.on_call), [30, 31]);
            roster.stopping = true;
            assert!(!uniques(roster).contains(&30) && roster.left_alone().is_empty());
            let ours = roster.ours().processes;
            assert!(!ours.contains(&proc(30, 1).ident) && !ours.contains(&proc(31, 1).ident));
        }
        let rosters = Rosters::default();
        *rosters.runs() = runs;
        assert!(rosters.everybody().is_superset(&[30, 31, 32].into()));
        // What a job has started itself is a part of it, whatever it is.
        let mut told = Told {
            on_call: [30].into(),
            ..Told::default()
        };
        let (runs, _) = two_runs(&[proc(30, 11)], &mut told, &mut Owners::new());
        assert_eq!(uniques(&runs[&1]), [11, 30]);
        assert!(runs[&1].on_call.is_empty());
    }

    #[test]
    fn a_service_of_macos_does_not_hide_what_it_has_started() {
        // Some of them run a program for whoever asks.
        let mut told = Told {
            on_call: [16, 30].into(),
            ..Told::default()
        };
        let table = [
            proc(16, 1),
            proc(17, 16),
            proc(30, 1),
            proc(31, 30),
            proc(32, 31),
        ];
        let (runs, unknown) = two_runs(&table, &mut told, &mut Owners::new());
        assert_eq!(
            strays(&runs),
            [(vec![17, 31], vec![31]), (vec![31], vec![31])]
        );
        assert_eq!(unknown, [31]);
    }

    #[test]
    fn what_shows_whose_it_is_counts_for_that_job_alone() {
        let table = [15, 30, 31, 32, 33, 34].map(|unique| proc(unique, 1));
        let of = |job, version| Found {
            owner: Some(job),
            version,
            ..Found::default()
        };
        let nobody = |not_from: &[JobId], version| Found {
            not_from: not_from.to_vec(),
            version,
            ..Found::default()
        };
        let mut owners = Owners::from([
            (30, of(1, 0)),
            // It has loaded another program since, which changes nothing.
            (31, of(2, 7)),
            (32, nobody(&[1, 2, 3], 0)),
            // Now it may say more.
            (33, nobody(&[1, 2], 7)),
            // The other one was not listed when somebody asked.
            (34, nobody(&[1], 0)),
        ]);
        let (runs, unknown) = two_runs(&table, &mut Told::default(), &mut owners);
        let first = (vec![15, 30, 32, 33, 34], vec![32, 33, 34]);
        let second = (vec![31, 32, 33, 34], vec![32, 33, 34]);
        assert_eq!(strays(&runs), [first, second]);
        assert_eq!(unknown, [33, 34]);
        for roster in runs.values() {
            // It is still not proven who has started it, so nobody stops it.
            assert_eq!(uniques(roster).len(), 1);
            assert_eq!(roster.ours().processes.len(), 2);
        }
        assert_eq!(owners[&15], of(1, 0));
    }

    #[test]
    fn that_only_one_can_have_started_it_counts_only_if_all_are_known() {
        let table = [1, 4, 10, 15].map(|unique| proc(unique, unique.min(2) - 1));
        let of = |runs: &BTreeMap<JobId, Roster>, job| -> Vec<(u64, bool)> {
            let strays = runs[&job].strays.iter();
            strays
                .map(|l| (l.ident.unique, l.may_be_anybodys))
                .collect()
        };
        let (told, owners) = (&mut Told::default(), &mut Owners::new());
        // The second one has just been handed over, so it may be from that.
        let begins = Roster::new(1, "boot", "L:2:1".into());
        let mut runs = BTreeMap::from([(1, roster()), (2, begins)]);
        let unknown = assign_strays(&mut runs, &table, told, 4, owners);
        assert_eq!((of(&runs, 1), unknown.len()), (vec![(15, true)], 1));
        // Now it is known that this one is younger.
        let second = Roster::new(1, "boot", "L:2:1".into());
        runs.insert(2, second.supervised_by(proc(20, 4).ident, Some(7)));
        let unknown = assign_strays(&mut runs, &table, told, 4, owners);
        assert_eq!((of(&runs, 1), unknown.len()), (vec![(15, false)], 0));
        // An older one that is to run again had nothing left when it ended.
        let older = Roster::new(1, "boot", "L:3:1".into());
        runs.insert(3, older.supervised_by(proc(5, 4).ident, Some(7)));
        let unknown = assign_strays(&mut runs, &table, told, 4, owners);
        assert_eq!((of(&runs, 1), unknown.len()), (vec![(15, false)], 0));
        assert_eq!(of(&runs, 3), []);
    }

    #[test]
    fn whose_it_is_shows_only_if_there_is_no_other() {
        let files = [(1, vec![(1, 1), (1, 2)]), (2, vec![(2, 1), (2, 2)])];
        let owner = |open: &[FileId]| owner(open, &files);
        assert_eq!(owner(&[(9, 9), (1, 2)]), Some(1));
        assert_eq!(owner(&[(2, 1), (2, 2)]), Some(2));
        assert_eq!(owner(&[(1, 1), (2, 1)]), None);
        assert_eq!(owner(&[(9, 9)]), None);
        assert_eq!(owner(&[]), None);
    }

    #[test]
    fn a_list_that_was_not_watching_learns_whom_to_leave_alone() {
        // Shell 13 has a terminal. Its child 14 started 15 and ended.
        let mut told = Told {
            terminals: [pid(13), pid(14)].into(),
            markers: [(15, "L:1:1"), (17, "L:1:1")].into(),
            ..Told::default()
        };
        let start = [proc(11, 10), proc(12, 11), proc(13, 12)];
        let mut watching = roster();
        see(
            &mut watching,
            &[&start[..], &[proc(14, 13)]].concat(),
            &mut told,
        );
        let later = [&start[..], &[proc(15, 14)]].concat();
        see(&mut watching, &later, &mut told);
        assert_eq!(uniques(&watching), [11]);
        // The terminal is closed now, so nothing points to it any more.
        let mut late = roster();
        late.learn(&watching);
        see(
            &mut late,
            &[proc(11, 10), proc(15, 14), proc(17, 16)],
            &mut told,
        );
        assert_eq!(uniques(&late), [11]);
        assert_eq!(reasons(&late), [(15, "started by one"), (17, "not proven")]);
        // A list of another run says nothing about this one.
        let mut other = Roster::new(2, "boot", "L:1:2".into());
        other.learn(&watching);
        assert!(other.known.is_empty());
    }

    #[test]
    fn ending_during_the_look_is_not_the_same_as_having_a_terminal() {
        // 11 was in the table, but had ended before anybody could ask.
        let mut told = Told {
            gone: [pid(11)].into(),
            ..Told::default()
        };
        let mut r = roster();
        see(&mut r, &[proc(11, 10), proc(12, 11)], &mut told);
        assert_eq!(uniques(&r), [12]);
        assert_eq!(r.left_alone().len(), 0);
        // What it had started and we did not see yet is found all the same.
        see(&mut r, &[proc(12, 11), proc(13, 11)], &mut Told::default());
        assert_eq!(uniques(&r), [12, 13]);
    }

    #[test]
    fn while_macos_does_not_say_nobody_is_signalled() {
        // For the command, 11, it does not matter: it is what was submitted.
        let mut told = Told {
            unknown: [pid(11), pid(12)].into(),
            ..Told::default()
        };
        let mut r = roster();
        see(&mut r, &[proc(11, 10), proc(12, 11)], &mut told);
        assert_eq!(uniques(&r), [11]);
        assert_eq!(r.left_alone().len(), 1, "it still counts as there");
        assert!(!r.ours().processes.contains(&proc(12, 11).ident));
        see(&mut r, &[proc(11, 10), proc(12, 11)], &mut Told::default());
        assert_eq!(uniques(&r), [11, 12]);
    }

    #[test]
    fn without_knowing_our_own_group_nobody_may_be_signalled() {
        let mut r = Roster::new(1, "boot", "L:1:1".into()).supervised_by(proc(10, 1).ident, None);
        see(&mut r, &[proc(11, 10)], &mut Told::default());
        assert_eq!(uniques(&r), [11], "it still counts as there");
        assert!(r.ours().coalitions.is_empty());
    }

    #[test]
    fn dead_processes_leave_the_list() {
        let mut r = roster();
        let nothing = &mut Told::default();
        see(&mut r, &[proc(11, 10)], nothing);
        assert!(see(&mut r, &[], nothing));
        assert!(uniques(&r).is_empty());
        see(&mut r, &[], nothing);
        assert!(r.known.is_empty());
    }

    #[test]
    fn a_child_is_recognised_even_after_it_has_ended() {
        let mut child = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let pid = child.id() as i32;
        while find(pid).is_some() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let ident = find_own_child(pid).expect("it has not been collected yet");
        assert!(ident.pid == pid && ident.unique > 0);
        child.wait().unwrap();
    }

    /// The fact on which every proof rests. Once a process has ended, macOS
    /// may name launchd instead, but nobody else, and its version stays.
    #[test]
    fn macos_knows_who_created_whom() {
        for script in [
            "/bin/sleep 20 & echo $!; read x",
            "(/bin/sleep 20; :) & echo $!; read x",
        ] {
            let mut shell = std::process::Command::new("/bin/sh")
                .args(["-c", script])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let creator = find(shell.id() as i32).unwrap().ident.unique;
            let mut line = String::new();
            let mut output = io::BufReader::new(shell.stdout.take().unwrap());
            io::BufRead::read_line(&mut output, &mut line).unwrap();
            let child: i32 = line.trim().parse().unwrap();
            let version = find(shell.id() as i32).unwrap().version;
            let family: Vec<Proc> = all()
                .unwrap()
                .into_iter()
                .filter(|p| p.parent == creator)
                .collect();
            assert!(family.iter().any(|p| p.ident.pid == child), "{script}");
            drop(shell.stdin.take());
            shell.wait().unwrap();
            for _ in 0..20 {
                let now = find(child).unwrap();
                let parent = now.parent;
                assert!(parent == creator || parent == 1, "{script}: {parent}");
                assert_eq!(now.parent_version, version, "{script}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            // The shell in between has started one of its own.
            let is_below = |p: &Proc| family.iter().any(|f| f.ident.unique == p.parent);
            let below: Vec<Proc> = all().unwrap().into_iter().filter(is_below).collect();
            for p in family.iter().chain(&below) {
                crate::testing::end_process(&p.ident);
            }
        }
    }

    /// Each job is a shell that starts something through another shell, which
    /// is gone at once, and then goes on.
    #[test]
    fn what_a_job_has_left_shows_whose_it_is() {
        use std::process::{Child, Command, Stdio};
        let folder = crate::testing::TempDir::new("strays");
        let home = Home::new(folder.path().to_owned());
        let boot = super::super::sys::boot_id().unwrap();
        let group = coalition(std::process::id() as i32);
        let own = find(std::process::id() as i32).unwrap().ident;
        let rosters = Rosters::new(Some(own.unique));
        let begin = |job: JobId, output: &str| -> (Child, Ident) {
            let dir = home.job(job);
            std::fs::create_dir_all(dir.lock().parent().unwrap()).unwrap();
            let log = std::fs::File::create(dir.log(1)).unwrap();
            std::fs::write(dir.lock(), "").unwrap();
            let told = folder.path().join(format!("{job}"));
            let (told, lock) = (told.display(), dir.lock());
            let output = output.replace("LOCK", lock.to_str().unwrap());
            let inner = format!("/bin/sleep 60 {output} & echo $! > {told}.new");
            let script = format!("/bin/sh -c '{inner}'; mv {told}.new {told}; exec /bin/sleep 60");
            let shell = Command::new("/bin/sh")
                .args(["-c", &script])
                .stdin(Stdio::null())
                .stdout(log)
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let left = loop {
                if let Ok(pid) = std::fs::read_to_string(told.to_string()) {
                    break find(pid.trim().parse().unwrap()).unwrap().ident;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            let supervisor = find(shell.id() as i32).unwrap().ident;
            let roster = Roster::new(1, &boot, format!("L:{job}:1"));
            let roster = roster.supervised_by(supervisor, group);
            rosters.runs().insert(job, roster);
            (shell, left)
        };
        let nowhere = "> /dev/null";
        let (mut first, by_its_log) = begin(1, "");
        let (mut second, by_its_lock) = begin(2, &format!("{nowhere} 9>>LOCK"));
        let (mut third, by_nothing) = begin(3, nowhere);
        // It only reads.
        let (mut fourth, not_by_this) = begin(4, &format!("{nowhere} 9<LOCK"));
        let left = [&by_its_log, &by_its_lock, &by_nothing, &not_by_this];

        let mut markers = Markers::default();
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = |who: &Ident| {
            asked.borrow_mut().push(who.clone());
            let mut files = Vec::new();
            open::written_by(who.pid, &mut |file| files.push(file));
            // As if macOS did not say everything about two of them. What it
            // has said about the first one is enough.
            let is_all = *who != by_its_lock && *who != by_nothing;
            Ok(open::Answer { files, is_all })
        };
        let mut look = || {
            rosters.refresh(&home, &mut markers, &ask).unwrap();
            let runs = rosters.runs();
            runs.values()
                .map(|roster| {
                    left.map(|who| {
                        let stray = roster.strays.iter().find(|l| l.ident == *who);
                        stray.map(|l| l.may_be_anybodys)
                    })
                })
                .collect::<Vec<_>>()
        };
        let seen = [(); 5].map(|()| look());
        // A new scheduler. It knows all four before it looks at the first one,
        // or everything would seem to be from that.
        for job in 1..=4 {
            rosters.save(&home, job).unwrap();
        }
        let rosters = Arc::new(Rosters::new(Some(own.unique)));
        let mut procs = MacProcesses::new(home.clone(), "L", &boot, rosters);
        procs.follow(&[(1, 1), (2, 1), (3, 1), (4, 1)]);
        let again = procs.look(1, 1, None).unwrap().strays;
        let again = left.map(|who| {
            let stray = again.iter().find(|l| l.ident == *who);
            stray.map(|l| l.may_be_anybodys)
        });
        for who in left {
            assert_eq!(is_on_call(&find(who.pid).unwrap()), Some(false));
            crate::testing::end_process(who);
        }
        for shell in [&mut first, &mut second, &mut third, &mut fourth] {
            crate::testing::end(shell);
        }
        let (mine, unclear) = (Some(false), Some(true));
        // Whoever was there when only the first one ran belongs to that.
        let before = [
            [mine, unclear, unclear, unclear],
            [None, unclear, unclear, unclear],
            [None, None, unclear, unclear],
            [None, None, None, unclear],
        ];
        assert_eq!(seen[0], before);
        let after = [
            [mine, None, unclear, unclear],
            [None, mine, unclear, unclear],
            [None, None, unclear, unclear],
            [None, None, None, unclear],
        ];
        assert_eq!(seen[1..], [(); 4].map(|()| after));
        assert_eq!(again, before[0]);
        // Nobody is asked about if there is nothing to be found out, and nobody
        // twice, unless there was no answer. Then it is given up in the end.
        let asked = asked.into_inner();
        let times = |who: &Ident| asked.iter().filter(|a| *a == who).count();
        assert_eq!(left.map(times), [0, 1, MAX_STUCK as usize, 1]);
    }

    #[test]
    fn services_of_macos_are_told_from_everything_else() {
        let program = |path: &str| is_service_program(Path::new(path));
        assert!(program(
            "/a/b.framework/XPCServices/c.d.xpc/Contents/MacOS/c"
        ));
        assert!(!program("/a/c.app/Contents/MacOS/c"));
        assert!(!program("/a/c.xpc/Contents/Helpers/c"));
        assert!(!program("/a/c.xpc/Contents/MacOS/more/c"));
        assert!(!program("/a/c.xpc") && !program("/bin/sleep") && !program(""));
        // One of Apple's own programs, but no service.
        let part = |path: &str| disk::is_part_of_macos(Path::new(path));
        assert_eq!(part("/System/Library/CoreServices/launchd.plist"), None);
        assert_eq!(part("/System/Library/CoreServices"), Some(true));
        assert_eq!(part("/System/Volumes/Data"), Some(false));
        let own = std::env::current_exe().unwrap();
        assert_eq!(part(own.to_str().unwrap()), Some(false));
        // Nobody even looks there, because it could be a dead network drive.
        assert_eq!(part("/there/is/none"), Some(false));
        // Nobody can say anything about a process that is not there.
        let gone = proc(u64::MAX, 1);
        assert_eq!(is_on_call(&gone), None);
        assert!(!Markers::default().is_on_call(&gone));

        let mut on_call = 0;
        for proc in all().unwrap() {
            let answer = is_on_call(&proc);
            let file = file_of(proc.ident.pid);
            if answer == Some(true) && find(proc.ident.pid).as_ref() == Some(&proc) {
                let file = file.unwrap();
                assert!(file.starts_with("/System"), "{}", file.display());
                assert_eq!(proc.parent, LAUNCHD);
                on_call += 1;
            }
        }
        // Some of them are always there.
        assert!(on_call > 0);
        let own = find(std::process::id() as i32).unwrap();
        assert_eq!(is_on_call(&own), Some(false));
        assert_eq!(is_on_call(&find(1).unwrap()), Some(false));
    }

    #[test]
    fn children_stay_in_the_group_of_their_parent() {
        let own = coalition(std::process::id() as i32);
        assert!(own.is_some());
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("20")
            .spawn()
            .unwrap();
        assert_eq!(coalition(child.id() as i32), own);
        assert_ne!(coalition(1), own);
        let who = find(child.id() as i32).unwrap().ident;
        assert_ne!(terminal(&who), Terminal::Gone);
        crate::testing::end(&mut child);
        assert_eq!(terminal(&who), Terminal::Gone);
    }

    #[test]
    fn a_supervisor_is_known_by_how_it_was_started() {
        let started = |program: &str, first: &str| {
            let text = format!("{program}\0\0\0\0name\0{first}\x005\x001\0HOME=/x\0");
            [&4i32.to_ne_bytes()[..], text.as_bytes()].concat()
        };
        assert!(is_supervisor(&started(
            &format!("/opt/bin/{NAME}-1.2"),
            RUN
        )));
        assert!(!is_supervisor(&started(&format!("/opt/{NAME}/other"), RUN)));
        assert!(!is_supervisor(&started(&format!("/opt/{NAME}"), "daemon")));
        assert!(!is_supervisor(b""));
    }

    #[test]
    fn reads_the_marker_only_from_the_environment() {
        let mut data = 2i32.to_ne_bytes().to_vec();
        data.extend(b"/usr/bin/tool\0\0\0\0tool\0SMARTQUEUE_JOB=fake:1:1\0PATH=/bin\0SMARTQUEUE_JOB=real:2:3\0");
        assert_eq!(variable_in(&data, JOB_ENV).as_deref(), Some("real:2:3"));
        assert_eq!(variable_in(b"\x01", JOB_ENV), None);
        assert_eq!(variable_in(&[], JOB_ENV), None);
    }

    #[test]
    fn loading_another_program_changes_the_version_but_not_the_identity() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sh")
            .args(["-c", "read line; exec /bin/sleep 20"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let before = find(pid).unwrap();
        child.stdin.take().unwrap().write_all(b"go\n").unwrap();
        let mut after = find(pid).unwrap();
        for _ in 0..500 {
            if after.version != before.version {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
            after = find(pid).unwrap();
        }
        crate::testing::end(&mut child);
        assert_ne!(after.version, before.version);
        assert_eq!(after.ident, before.ident);
    }
}
