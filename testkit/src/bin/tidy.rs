//! Runs a test program and ends whatever it leaves behind, however it ends
//! itself: it has passed or failed, takes too long, was killed, or whoever has
//! started the tests is gone. If all tests have passed and something is left
//! nevertheless, that is a failure.
//!
//! Cargo runs every test program like this, see `.cargo/config.toml` and
//! `scripts/tidy.sh`.
//!
//! The one that looks after the tests is another process, in a session of its
//! own and not below this one, so that nobody ends it together with them.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::macos::fs::MetadataExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::{Duration, Instant};

use smartqueue::mac::{proc, sys};
use smartqueue::ports::Ident;
use testkit::{Family, RUN, described};

const USAGE: &str = "tidy [--for PID] PROGRAM [ARGUMENT]...
tidy --where      prints where this program is

PID is who waits for the tests. They end if it is gone.

SMARTQUEUE_TEST_LIMIT is how many seconds a test program may take, 1800 unless
it is set.";

const LIMIT: &str = "SMARTQUEUE_TEST_LIMIT";
const LOOK_AFTER: &str = "--look-after";
const PASSED: &str = "passed";
const CLEAN: &str = "clean";

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let texts: Vec<_> = args.iter().map(|a| a.to_str().unwrap_or("")).collect();
    let done = match texts.as_slice() {
        ["--where"] => std::env::current_exe().map(|path| {
            println!("{}", path.display());
            0
        }),
        [LOOK_AFTER, run, folder] => look_after(run, Path::new(folder)),
        [] | ["" | "--help"] => {
            eprintln!("{USAGE}");
            Ok(2)
        }
        ["--for", starter, _, ..] => match starter.parse() {
            Ok(starter) => run(starter, &args[2..]),
            Err(_) => Err(io::Error::other(USAGE)),
        },
        _ => run(parent(), &args),
    };
    let code = done.unwrap_or_else(|error| {
        say(&format!("the tests cannot be looked after: {error}"));
        1
    });
    std::process::exit(code);
}

/// Nobody may be there any more who reads it. That must not keep us from the
/// rest.
fn say(text: &str) {
    let _ = writeln!(io::stderr(), "tidy: {text}");
}

fn answer(text: &str) {
    let _ = writeln!(io::stdout(), "{text}");
}

fn who(pid: u32) -> io::Result<Ident> {
    let found = i32::try_from(pid).ok().and_then(proc::find);
    let found = found.ok_or_else(|| io::Error::other(format!("process {pid} is not there")));
    found.map(|p| p.ident)
}

fn parent() -> i32 {
    // SAFETY: no arguments.
    unsafe { libc::getppid() }
}

/// Who runs the tests, and a random number. If these are tests of tests, the
/// others come first, so that whatever these start belongs to them as well.
fn new_run() -> io::Result<String> {
    let own = who(std::process::id())?;
    let own = format!("{}.{}.{}", own.pid, own.unique, sys::random_id());
    Ok(match outer_run() {
        Some(outer) => format!("{outer}/{own}"),
        None => own,
    })
}

fn outer_run() -> Option<String> {
    let run = std::env::var(RUN).ok()?;
    // Somebody may have copied it from tests that are over.
    first_runner(&run).filter(proc::is_alive).map(|_| run)
}

/// A short name: the ones of the sockets in it must have less than 104 bytes.
fn new_folder() -> io::Result<PathBuf> {
    let name = format!("sq-{}", &sys::random_id()[..8]);
    let usual = std::env::temp_dir().join(&name);
    let short = Path::new("/private/tmp").join(&name);
    // Below the one of the outer tests, if there are any.
    let folders = match outer_run() {
        Some(_) => vec![usual],
        None => vec![short, usual],
    };
    let mut failure = None;
    for folder in folders {
        match fs::DirBuilder::new().mode(0o700).create(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) => {
                let what = format!("{} cannot be created: {error}", folder.display());
                failure.get_or_insert(io::Error::other(what));
            }
        }
    }
    Err(failure.expect("there was one to try"))
}

fn run(starter: i32, command: &[OsString]) -> io::Result<i32> {
    // Nobody waits for us from the beginning.
    let is_gone = || parent() != starter || starter == 1;
    if is_gone() {
        return Err(io::Error::other("whoever has started the tests is gone"));
    }
    let limit = std::env::var(LIMIT).ok().and_then(|text| text.parse().ok());
    let limit = Duration::from_secs(limit.unwrap_or(1800));
    let run = new_run()?;
    let folder = new_folder()?;
    let (mut watcher, mut answers) = match start_watcher(&run, &folder) {
        Ok(both) => both,
        Err(error) => {
            // Nobody else does it, and nothing is in it yet.
            let _ = fs::remove_dir(&folder);
            return Err(error);
        }
    };
    let begun = Instant::now();
    let mut tests = Command::new(&command[0]);
    tests.args(&command[1..]);
    tests.env(RUN, &run).env("TMPDIR", &folder);
    // So everything that does not begin one of its own can be recognised by it.
    let own_session = || match unsafe { libc::setsid() } {
        -1 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    };
    // SAFETY: it may be called between fork and exec.
    unsafe { tests.pre_exec(own_session) };
    let mut tests = tests.spawn()?;
    let mut tell = watcher.stdin.take().expect("a pipe");
    let leader = i32::try_from(tests.id()).ok();
    let leader = leader.and_then(proc::find_own_child);
    let leader = leader.ok_or_else(|| io::Error::other("the tests are nowhere"))?;
    writeln!(tell, "{} {}", leader.pid, leader.unique)?;
    let mut gone_since = None;
    let ended = loop {
        // Whoever debugs a program becomes its parent, until it lets it go.
        let is_debugged = match tests.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => false,
            Err(error) if error.raw_os_error() == Some(libc::ECHILD) => true,
            Err(error) => return Err(error),
        };
        if is_gone() {
            break Err("whoever has started the tests is gone".to_owned());
        }
        if !is_debugged && begun.elapsed() > limit {
            break Err(format!("the tests take longer than {} s", limit.as_secs()));
        }
        if proc::is_alive(&leader) {
            gone_since = None;
        } else if gone_since.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(10) {
            break Err("nobody says how the test program has ended".to_owned());
        }
        thread::sleep(Duration::from_millis(20));
    };
    if ended.as_ref().is_ok_and(ExitStatus::success) {
        writeln!(tell, "{PASSED}")?;
    }
    // It has been waiting for the end of this pipe. Only then a word about it:
    // that takes for ever if nobody reads it.
    drop(tell);
    if let Err(why) = &ended {
        say(&format!("{why}, so they are ended"));
    }
    let mut answer = String::new();
    answers.read_to_string(&mut answer)?;
    let is_clean = answer.trim() == CLEAN;
    if answer.is_empty() {
        say("whoever looks after the tests has gone, so something may be left");
    }
    Ok(match ended {
        Ok(status) if status.success() => i32::from(!is_clean),
        Ok(status) => status.code().unwrap_or_else(|| {
            let signal = status.signal().unwrap_or(0);
            say(&format!("the test program was ended by signal {signal}"));
            128 + signal
        }),
        Err(_) => 1,
    })
}

/// It is there and knows whom to look after when this returns.
fn start_watcher(run: &str, folder: &Path) -> io::Result<(Child, BufReader<ChildStdout>)> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args([LOOK_AFTER, run]).arg(folder);
    command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let leave = || {
        // SAFETY: this is the only thread of the new process. The one in
        // between ends without another word, so launchd gets the new one.
        unsafe {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            match libc::fork() {
                -1 => return Err(io::Error::last_os_error()),
                0 => {}
                _ => libc::_exit(0),
            }
            for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
        Ok(())
    };
    // SAFETY: it calls nothing that is not allowed between fork and exec.
    unsafe { command.pre_exec(leave) };
    let mut watcher = command.spawn()?;
    let (input, output) = (watcher.stdin.take(), watcher.stdout.take());
    watcher.wait()?;
    watcher.stdin = input;
    let mut answers = BufReader::new(output.expect("a pipe"));
    let mut ready = String::new();
    answers.read_line(&mut ready)?;
    if ready.is_empty() {
        return Err(io::Error::other("whoever should do that does not run"));
    }
    Ok((watcher, answers))
}

/// Until the other end of our standard input is closed, which macOS does if
/// nobody else does it.
fn look_after(run: &str, folder: &Path) -> io::Result<i32> {
    let has_mark = |p: &proc::Proc| {
        let mark = proc::variable(p.ident.pid, RUN);
        let rest = mark.as_deref().and_then(|mark| mark.strip_prefix(run));
        rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    let root = run.rsplit('/').next().and_then(runner);
    let root = root.ok_or_else(|| io::Error::other(USAGE))?;
    // The tests begin after this process.
    let own = who(std::process::id())?;
    let version = proc::find(root.pid).filter(|p| p.ident == root);
    let version = version.map_or(0, |p| p.version);
    let mut family = Family::new(&own, |_| false)?.children_of(root.unique, version);
    answer("ready");
    let (tell, told) = channel();
    thread::spawn(move || {
        for line in io::stdin().lines().map_while(Result::ok) {
            let _ = tell.send(line);
        }
    });
    let mut have_passed = false;
    loop {
        match told.recv_timeout(Duration::from_millis(50)) {
            Ok(line) if line == PASSED => have_passed = true,
            Ok(line) => {
                let (pid, unique) = line.split_once(' ').unwrap_or_default();
                if let (Ok(pid), Ok(unique)) = (pid.parse(), unique.parse()) {
                    family.begins_with(&Ident { pid, unique });
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        // Children whose parent is gone by the end can still be told by it.
        let _ = family.look();
    }

    // Some end by themselves as soon as they notice that the tests are over.
    let limit = Instant::now() + Duration::from_secs(5);
    let mut living = family.look();
    while have_passed && !living.as_ref().is_ok_and(Vec::is_empty) && Instant::now() < limit {
        thread::sleep(Duration::from_millis(50));
        living = family.look();
    }
    let living = living.unwrap_or_default();
    let mut is_clean = living.is_empty() || !have_passed;
    // Everything is said at the end, because that takes for ever if nobody
    // reads it.
    let still_there = |one| format!("still there after the tests: {}", described(one));
    let mut report: Vec<String> = living.iter().map(still_there).collect();
    let left = family.end("the tests are over", Path::new("/dev/null"));
    if !living.is_empty() && left.is_empty() {
        report.push(format!("ended {} of them", living.len()));
    }
    for one in left {
        is_clean = false;
        report.push(format!("cannot be ended: {one}"));
    }
    // Their creators were gone before we have seen them, or somebody has copied
    // the environment of the tests.
    let mut unsure = proc::all().unwrap_or_default();
    unsure.retain(|p| !family.knows(&p.ident) && has_mark(p));
    for one in &unsure {
        report.push(format!(
            "perhaps left by these tests, but that is not certain, so it is not touched: {}",
            described(&one.ident)
        ));
    }
    if !unsure.is_empty() {
        is_clean = false;
        report.push(format!(
            "it may use {}, so that stays as well",
            folder.display()
        ));
    }

    let names = fs::read_dir(folder)?.flatten().map(|f| f.file_name());
    let names: Vec<_> = names.collect();
    if have_passed && !names.is_empty() {
        is_clean = false;
        report.push(format!("still in the temporary folder: {names:?}"));
    }
    if unsure.is_empty()
        && let Err(error) = remove(folder)
    {
        is_clean = false;
        report.push(format!("{} cannot be removed: {error}", folder.display()));
    }
    for one in of_earlier_runs(&root) {
        is_clean = false;
        report.push(format!("left by earlier tests, not touched: {one}"));
    }
    for line in report {
        say(&line);
    }
    answer(if is_clean { CLEAN } else { "not clean" });
    Ok(i32::from(!is_clean))
}

fn first_runner(run: &str) -> Option<Ident> {
    run.split('/').next().and_then(runner)
}

fn runner(one: &str) -> Option<Ident> {
    let mut parts = one.split('.');
    let pid = parts.next()?.parse().ok()?;
    let unique = parts.next()?.parse().ok()?;
    Some(Ident { pid, unique })
}

/// Tests whose runner is gone, and whoever looked after them as well. As long as
/// the first one is there, somebody looks after all those below it.
///
/// If somebody has copied it from such tests and starts others with it, `root`
/// and everybody above it has it as well.
fn of_earlier_runs(root: &Ident) -> Vec<String> {
    let own = std::process::id();
    let is_left = |pid| {
        let run = proc::variable(pid, RUN);
        run.is_some_and(|run| first_runner(&run).is_none_or(|who| !proc::is_alive(&who)))
    };
    // It may be busy with that at this very moment.
    let limit = Instant::now() + Duration::from_secs(20);
    loop {
        let mut left = proc::all().unwrap_or_default();
        let parents: HashMap<_, _> = left.iter().map(|p| (p.ident.unique, p.parent)).collect();
        let above = |who: &u64| parents.get(who).copied().filter(|parent| parent != who);
        let above: HashSet<_> = std::iter::successors(Some(root.unique), above).collect();
        left.retain(|p| {
            let is_one_of_us =
                above.contains(&p.ident.unique) || p.ident.pid.cast_unsigned() == own;
            !is_one_of_us && is_left(p.ident.pid)
        });
        if left.is_empty() || Instant::now() > limit {
            return left.iter().map(|p| described(&p.ident)).collect();
        }
        thread::sleep(Duration::from_millis(500));
    }
}

/// Also what a test has locked or closed. The folder is our own, and links are
/// not followed.
fn remove(folder: &Path) -> io::Result<()> {
    if fs::remove_dir_all(folder).is_ok() {
        return Ok(());
    }
    open_up(folder)?;
    fs::remove_dir_all(folder)
}

fn open_up(path: &Path) -> io::Result<()> {
    let about = fs::symlink_metadata(path)?;
    if about.st_flags() != 0 {
        let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
        // SAFETY: a path that ends with a zero. A link itself is meant.
        if unsafe { libc::lchflags(name.as_ptr(), 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    if about.is_dir() {
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        for entry in fs::read_dir(path)? {
            open_up(&entry?.path())?;
        }
    }
    Ok(())
}
