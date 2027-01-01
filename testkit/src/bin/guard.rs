//! Watches the machine while tests run. Writes one line of readings every
//! half second and ends the tests if they take too much, if everything else
//! on the machine is running short of memory, or if whoever has started this
//! program, and drives the tests, is gone.
//!
//! Whatever runs a program of the test folder counts towards the limit, and so
//! does everything that was started by it. Signals only ever go to processes
//! on the list that whoever drives the tests keeps, and to their descendants.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use smartqueue::mac::clock::SystemClock;
use smartqueue::mac::memory::MacMemory;
use smartqueue::mac::proc::{self, Proc};
use smartqueue::mac::signal::{self, Ours};
use smartqueue::mac::sys;
use smartqueue::ports::{Clock, Ident, MemoryReader};

const USAGE: &str = "guard --dir TEST_FOLDER --out FILE --list FILE
  [--cap-mb MB]          most that all test processes may use (default 4096)
  [--floor-mb MB]        least memory to leave available (default 14336)
  [--label NAME]         launchd job to remove first, one of our test jobs
  [--also PID]           report this process too, only by looking (repeatable)
  [--every-ms MS]        default 500
  [--until FILE]         stop watching as soon as this file exists";

const MB: u64 = 1 << 20;

struct Options {
    dir: PathBuf,
    out: PathBuf,
    list: PathBuf,
    cap: u64,
    floor: u64,
    labels: Vec<String>,
    also: Vec<i32>,
    every: Duration,
    until: Option<PathBuf>,
}

fn read_options() -> Result<Options, String> {
    let (mut dir, mut out, mut list) = (None, None, None);
    let (mut cap, mut floor, mut every, mut until) = (4096, 14336, 500, None);
    let (mut labels, mut also) = (Vec::new(), Vec::new());
    let mut args = std::env::args().skip(1);
    while let Some(name) = args.next() {
        let value = args
            .next()
            .ok_or(format!("{name} needs a value\n{USAGE}"))?;
        let bad = |_| format!("{name}: {value} is not a number");
        match name.as_str() {
            "--dir" => {
                dir = Some(
                    PathBuf::from(&value)
                        .canonicalize()
                        .map_err(|e| e.to_string())?,
                )
            }
            "--out" => out = Some(PathBuf::from(value)),
            "--list" => list = Some(PathBuf::from(value)),
            "--cap-mb" => cap = value.parse().map_err(bad)?,
            "--floor-mb" => floor = value.parse().map_err(bad)?,
            "--every-ms" => every = value.parse().map_err(bad)?,
            "--also" => also.push(value.parse().map_err(bad)?),
            "--until" => until = Some(PathBuf::from(value)),
            "--label" if value.starts_with("smartqueue.test.") => labels.push(value),
            _ => return Err(format!("unknown option {name}\n{USAGE}")),
        }
    }
    let dir = dir.ok_or(USAGE)?;
    if dir.components().count() < 5 {
        return Err(format!("{} is not a test folder", dir.display()));
    }
    Ok(Options {
        dir,
        out: out.ok_or(USAGE)?,
        list: list.ok_or(USAGE)?,
        cap: cap * MB,
        floor: floor * MB,
        labels,
        also,
        every: Duration::from_millis(every),
        until,
    })
}

/// Keeps track of which processes belong to the tests.
struct Family {
    dir: PathBuf,
    ours: HashSet<u64>,
    /// Whether a process we have met before runs a program of the test folder.
    seen: HashMap<(u64, i32), bool>,
}

impl Family {
    fn update(&mut self, table: &[Proc]) -> Vec<Ident> {
        let own = std::process::id() as i32;
        let mut seen = HashMap::new();
        let mut living = Vec::new();
        for Proc {
            ident,
            parent,
            version,
            ..
        } in table
        {
            // The guard's own children are not tests.
            if ident.pid == own {
                continue;
            }
            let from_dir = *self
                .seen
                .entry((ident.unique, *version))
                .or_insert_with(|| program(ident.pid).is_some_and(|p| p.starts_with(&self.dir)));
            seen.insert((ident.unique, *version), from_dir);
            if from_dir || self.ours.contains(&ident.unique) || self.ours.contains(parent) {
                self.ours.insert(ident.unique);
                living.push(ident.clone());
            }
        }
        self.seen = seen;
        living
    }
}

fn program(pid: i32) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: at most `buffer.len()` bytes are written.
    let got = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    let got = usize::try_from(got).ok().filter(|&n| n > 0)?;
    Some(Path::new(std::ffi::OsStr::from_bytes(&buffer[..got])).to_owned())
}

/// CPU time in nanoseconds and memory of a process.
#[allow(deprecated)] // the replacement for `mach_timebase_info` is another crate
fn usage(pid: i32) -> Option<(u64, u64)> {
    // SAFETY: `info` is large enough for the requested version; the time base
    // is a plain struct filled in by the call.
    unsafe {
        let mut info: libc::rusage_info_v4 = std::mem::zeroed();
        if libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V4, (&raw mut info).cast()) != 0 {
            return None;
        }
        let mut base = libc::mach_timebase_info { numer: 0, denom: 0 };
        libc::mach_timebase_info(&raw mut base);
        let ticks = info.ri_user_time + info.ri_system_time;
        Some((
            ticks * u64::from(base.numer) / u64::from(base.denom.max(1)),
            info.ri_phys_footprint,
        ))
    }
}

/// How long an empty command takes: the simplest sign of a sluggish machine.
fn empty_command_ms() -> f64 {
    let begun = Instant::now();
    let _ = Command::new("/usr/bin/true").status();
    begun.elapsed().as_secs_f64() * 1000.0
}

fn write_line(path: &Path, line: &serde_json::Value) {
    let file = OpenOptions::new().append(true).create(true).open(path);
    let _ = file.and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
}

/// The processes on the list and everything that descends from them.
struct Listed {
    file: PathBuf,
    ours: Ours,
    /// Whoever drives the tests, once it is gone. What it has started itself is
    /// not on its list.
    driver: Option<Proc>,
    /// The versions of all of them, also of those that have ended. macOS may name
    /// somebody else as the parent of their children, but not another version.
    versions: HashSet<i32>,
    /// This process. Whatever the driver has started before it is not a test: the
    /// driver may have been a shell until then, and keeps its number.
    own: Ident,
    /// Programs of somebody else that are only watched.
    strangers: HashSet<Ident>,
}

impl Listed {
    fn update(&mut self, table: &[Proc]) {
        if let Some(list) = std::fs::read(&self.file)
            .ok()
            .and_then(|data| serde_json::from_slice::<Ours>(&data).ok())
            && list.boot_id == self.ours.boot_id
        {
            self.ours.processes.extend(list.processes);
            self.ours.coalitions.extend(list.coalitions);
            self.ours.since = list.since;
        }
        let mut family: HashSet<u64> = self.ours.processes.iter().map(|p| p.unique).collect();
        for one in table {
            let who = &one.ident;
            // Older systems say 0 about everybody.
            let has = |version| one.parent_version == version && version != 0;
            let by_driver = self.driver.as_ref().is_some_and(|driver| {
                who.unique > self.own.unique
                    && (one.parent == driver.ident.unique || has(driver.version))
            });
            let is_ours = by_driver
                || family.contains(&who.unique)
                || family.contains(&one.parent)
                || self.versions.contains(&one.parent_version);
            if is_ours && *who != self.own && !self.strangers.contains(who) {
                family.insert(who.unique);
                self.ours.processes.insert(who.clone());
                if one.version != 0 {
                    self.versions.insert(one.version);
                }
            }
        }
    }
}

/// What launchd has got from the tests with this folder meanwhile. All of these
/// names begin with the random part of the one of the folder.
fn labels_of(dir: &Path) -> Vec<String> {
    let id = dir.file_name().and_then(|name| name.to_str());
    let id = id.and_then(|name| name.strip_prefix("smartqueue-test-"));
    let Some(id) = id.filter(|id| id.len() >= 8) else {
        return Vec::new();
    };
    let begin = format!("smartqueue.test.{id}.");
    let list = Command::new("/bin/launchctl").arg("list").output();
    let list = list.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let list = list.unwrap_or_default();
    let labels = list.lines().filter_map(|line| line.split('\t').nth(2));
    let ours = labels.filter(|label| label.starts_with(&begin));
    ours.map(str::to_owned).collect()
}

fn end_the_tests(options: &Options, listed: &mut Listed, why: &str) {
    write_line(
        &options.out,
        &serde_json::json!({"at": SystemClock.wall_ms(), "ending_tests": why}),
    );
    // Whoever drives the tests looks for this file.
    let _ = std::fs::write(options.dir.join("ended-by-guard"), why);
    // SAFETY: no arguments.
    let user = unsafe { libc::getuid() };
    let mut labels: BTreeSet<_> = labels_of(&options.dir).into_iter().collect();
    labels.extend(options.labels.iter().cloned());
    for label in &labels {
        // Otherwise launchd would start the scheduler again.
        let _ = Command::new("/bin/launchctl")
            .args(["bootout", &format!("gui/{user}/{label}")])
            .status();
    }
    let log = options.out.with_extension("signals");
    for _ in 0..50 {
        let table = proc::all().unwrap_or_default();
        listed.update(&table);
        let living: Vec<_> = table
            .iter()
            .map(|p| &p.ident)
            .filter(|i| listed.ours.processes.contains(i) && !listed.strangers.contains(i))
            .collect();
        if living.is_empty() && !table.is_empty() {
            break;
        }
        for who in living {
            signal::send(
                &listed.ours,
                who,
                libc::SIGKILL,
                "the guard ends the tests",
                &log,
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn main() {
    let options = read_options().unwrap_or_else(|message| {
        eprintln!("{message}");
        std::process::exit(2)
    });
    let reader = MacMemory::new().expect("the machine tells its memory size");
    let mut family = Family {
        dir: options.dir.clone(),
        ours: HashSet::new(),
        seen: HashMap::new(),
    };
    let boot_id = sys::boot_id().expect("the machine tells its boot id");
    let ours = Ours {
        boot_id,
        since: u64::MAX,
        processes: HashSet::new(),
        coalitions: HashSet::new(),
        came_from: HashMap::new(),
    };
    let own = proc::find(std::process::id() as i32).expect("we are alive");
    let strangers = options.also.iter().filter_map(|&pid| proc::find(pid));
    let mut listed = Listed {
        file: options.list.clone(),
        ours,
        driver: None,
        versions: HashSet::new(),
        own: own.ident,
        strangers: strangers.map(|p| p.ident).collect(),
    };
    let mut reported = HashSet::new();
    // SAFETY: no arguments.
    let parent = || unsafe { libc::getppid() };
    // Everybody whose parent is gone belongs to launchd, which drives no tests.
    let driver = proc::find(parent());
    let driver = driver.filter(|p| p.ident.pid != 1 && p.ident.pid == parent());
    while !options.until.as_ref().is_some_and(|f| f.exists()) {
        let round = Instant::now();
        let table = proc::all().unwrap_or_default();
        let tests = family.update(&table);
        listed.update(&table);
        // Written down once each, so that signals can be checked afterwards.
        let new: Vec<_> = tests
            .iter()
            .filter(|t| reported.insert(t.unique))
            .map(|t| t.unique)
            .collect();
        let used: u64 = tests.iter().filter_map(|t| proc::footprint(t.pid)).sum();
        let memory = reader.read().ok();
        let also: Vec<_> = options
            .also
            .iter()
            .map(|&pid| {
                let usage = usage(pid);
                serde_json::json!({"pid": pid, "cpu_ms": usage.map(|u| u.0 / 1_000_000), "mb": usage.map(|u| u.1 / MB)})
            })
            .collect();
        write_line(
            &options.out,
            &serde_json::json!({
                "at": SystemClock.wall_ms(),
                "tests": tests.len(),
                "ours": new,
                "tests_mb": used / MB,
                "available_mb": memory.map(|m| m.available / MB),
                "memory": memory,
                "empty_command_ms": empty_command_ms(),
                "also": also,
            }),
        );
        let is_driven = driver.as_ref().is_some_and(|p| p.ident.pid == parent());
        let trouble = if !is_driven {
            let own = proc::coalition(std::process::id() as i32);
            listed.ours.coalitions.extend(own);
            listed.driver.clone_from(&driver);
            Some("nobody drives the tests any more".into())
        } else if used > options.cap {
            Some(format!("the tests use {} MB", used / MB))
        } else {
            // Not knowing is a reason to stop, not to go on.
            memory.map_or(Some("the memory cannot be read".into()), |m| {
                if m.available < options.floor {
                    Some(format!("only {} MB are available", m.available / MB))
                } else if m.pressure > 1 {
                    Some(format!("macOS reports memory pressure {}", m.pressure))
                } else {
                    None
                }
            })
        };
        if let Some(why) = trouble {
            end_the_tests(&options, &mut listed, &why);
            std::process::exit(1);
        }
        std::thread::sleep(options.every.saturating_sub(round.elapsed()));
    }
}
