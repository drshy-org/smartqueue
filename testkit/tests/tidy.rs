//! Whatever a test program starts ends with it, and nothing else does.

use std::fs;
use std::io::{BufRead, BufReader};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use smartqueue::mac::{proc, sys};
use smartqueue::ports::Ident;
use testkit::{Family, RUN, end_child};

const TIDY: &str = env!("CARGO_BIN_EXE_tidy");
const PYTHON: &str = "/usr/bin/python3";

/// A test program that says where its folder is, the numbers of two processes
/// that it has left behind, and what is said about them in their environment.
/// One has a session of its own, as services do, and its parents are gone. The
/// other is a program of macOS, and its parent has ended at once. It goes on when
/// somebody has read that.
const TESTS: &str = r#"
import os, signal, subprocess, sys, time
def leave():
    if os.fork(): time.sleep(0.3); os._exit(0)
    os.setsid()
    if os.fork(): time.sleep(0.3); os._exit(0)
script = "import os, time\nprint(os.getpid(), flush=True)\ntime.sleep(300)"
child = subprocess.Popen([sys.executable, "-c", script], preexec_fn=leave, stdout=subprocess.PIPE)
far = child.stdout.readline().decode().strip()
shell = ["/bin/sh", "-c", "/bin/sleep 300 >/dev/null 2>&1 & echo $!"]
near = subprocess.run(shell, stdout=subprocess.PIPE).stdout.decode().strip()
folder = os.environ["TMPDIR"]
open(folder + "/file", "w").close()
print(folder, far, near, os.environ["SMARTQUEUE_TEST_RUN"], flush=True)
while not os.path.exists(folder + "/go"): time.sleep(0.01)
os.remove(folder + "/go")
"#;

struct Run {
    process: Option<Child>,
    folder: PathBuf,
    left: Vec<i32>,
    mark: String,
}

impl Run {
    /// `then` is what the test program does after that.
    fn new(then: &str, limit: &str) -> Self {
        Run::with(&[], then, limit)
    }

    /// `outer`: what runs whoever runs the test program.
    fn with(outer: &[&str], then: &str, limit: &str) -> Self {
        let mut process = Command::new(TIDY)
            .args(outer)
            .args([PYTHON, "-c", &format!("{TESTS}{then}")])
            .env("SMARTQUEUE_TEST_LIMIT", limit)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let mut output = BufReader::new(process.stdout.take().unwrap());
        output.read_line(&mut line).unwrap();
        Run {
            process: Some(process),
            ..Run::told(&line)
        }
    }

    fn told(line: &str) -> Self {
        let mut words = line.split_whitespace();
        let folder = PathBuf::from(words.next().unwrap());
        let left: Vec<i32> = words.by_ref().take(2).map(|w| w.parse().unwrap()).collect();
        assert!(left.len() == 2 && left.iter().all(|&pid| proc::find(pid).is_some()));
        fs::write(folder.join("go"), "").unwrap();
        Run {
            process: None,
            folder,
            left,
            mark: words.next().unwrap().to_owned(),
        }
    }

    /// Exit code and messages. By then nothing may be there any more.
    fn end(&mut self) -> (Option<i32>, String) {
        let Output { status, stderr, .. } =
            self.process.take().unwrap().wait_with_output().unwrap();
        let said = String::from_utf8(stderr).unwrap();
        assert!(self.is_gone(), "{said}");
        (status.code(), said)
    }

    fn is_gone(&self) -> bool {
        self.left.iter().all(|&pid| proc::find(pid).is_none()) && !self.folder.exists()
    }

    fn goes(&self) {
        let limit = Instant::now() + Duration::from_secs(20);
        while !self.is_gone() {
            let (left, folder) = (&self.left, &self.folder);
            assert!(Instant::now() < limit, "{left:?} or {folder:?} is there");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn tests_that_pass_and_leave_something_have_failed() {
    let mut run = Run::new("", "60");
    let (code, said) = run.end();
    assert_eq!(code, Some(1), "{said}");
    for pid in &run.left {
        let line = format!("still there after the tests: {pid} ");
        assert!(said.contains(&line), "{said}");
    }
    let line = "still in the temporary folder: [\"file\"]";
    assert!(said.contains(line), "{said}");
}

#[test]
fn tests_that_fail_leave_nothing() {
    let (code, said) = Run::new("sys.exit(101)", "60").end();
    assert_eq!(code, Some(101), "{said}");
}

#[test]
fn tests_that_are_ended_by_a_signal_leave_nothing() {
    let (code, said) = Run::new("signal.alarm(1); time.sleep(300)", "60").end();
    assert_eq!(code, Some(128 + libc::SIGALRM), "{said}");
}

#[test]
fn tests_that_take_too_long_are_ended() {
    let (code, said) = Run::new("time.sleep(300)", "10").end();
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("longer than 10 s"), "{said}");
}

/// With SIGKILL, as somebody does it who cannot wait any more.
#[test]
fn tests_that_are_cut_off_leave_nothing() {
    let mut run = Run::new("time.sleep(300)", "60");
    let process = run.process.take().unwrap();
    end_child(process, "cut off", Path::new("/dev/null"));
    run.goes();
}

/// Those who look after the inner ones are ended together with them.
#[test]
fn tests_of_tests_that_are_cut_off_leave_nothing() {
    let mut run = Run::with(&[TIDY], "time.sleep(300)", "60");
    let process = run.process.take().unwrap();
    end_child(process, "cut off", Path::new("/dev/null"));
    run.goes();
}

/// Only whoever has started them is ended.
#[test]
fn tests_end_if_nobody_waits_for_them_any_more() {
    let folder = std::env::temp_dir().join(sys::random_id());
    fs::create_dir(&folder).unwrap();
    let told = folder.join("told");
    let shell = Command::new("/bin/sh")
        .args(["-c", "\"$0\" \"$@\" >told & wait", TIDY, PYTHON, "-c"])
        .arg(format!("{TESTS}time.sleep(300)"))
        .current_dir(&folder)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let limit = Instant::now() + Duration::from_secs(20);
    let line = loop {
        let text = fs::read_to_string(&told).unwrap_or_default();
        if text.ends_with('\n') {
            break text;
        }
        assert!(Instant::now() < limit, "the tests say nothing");
        thread::sleep(Duration::from_millis(20));
    };
    end_child(shell, "cut off", Path::new("/dev/null"));
    Run::told(&line).goes();
    fs::remove_dir_all(&folder).unwrap();
}

/// Runs a script in a session of its own, by which everything can be recognised
/// that comes from it.
fn in_a_session(script: &str) -> Command {
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", script]);
    let begin = || match unsafe { libc::setsid() } {
        -1 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    };
    // SAFETY: it may be called between fork and exec.
    unsafe { shell.pre_exec(begin) };
    shell
}

/// How many of them were still there.
fn end_session(leader: &Ident) -> usize {
    let own = proc::find(std::process::id() as i32).unwrap().ident;
    let mut family = Family::new(&own, |_| false).unwrap();
    family.begins_with(leader);
    let living = family.look().unwrap().len();
    let left = family.end("end of the test", Path::new("/dev/null"));
    assert_eq!(left, Vec::<String>::new());
    living
}

/// Somebody has a look at what the tests are doing, and has taken over
/// everything that they have in their environment. Whoever has started the
/// second one is gone at once.
#[test]
fn a_stranger_is_left_alone() {
    let mut run = Run::new("time.sleep(2); sys.exit(101)", "60");
    let stranger = Command::new(PYTHON)
        .args(["-c", "import time; time.sleep(300)"])
        .env(RUN, &run.mark)
        .env("SMARTQUEUE_HOME", &run.folder)
        .current_dir(&run.folder)
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let script = format!("({PYTHON} -c 'import time; time.sleep(300)' >/dev/null 2>&1 & echo $!)");
    let shell = in_a_session(&script)
        .env(RUN, &run.mark)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let leader = proc::find_own_child(shell.id() as i32).unwrap();
    let output = shell.wait_with_output().unwrap();
    let orphan = String::from_utf8(output.stdout).unwrap();
    let process = run.process.take().unwrap();
    let said = process.wait_with_output().unwrap().stderr;
    let said = String::from_utf8(said).unwrap();
    // This fails if it is not alive any more.
    let strangers = [stranger.id().to_string(), orphan.trim().to_owned()];
    end_child(stranger, "end of the test", Path::new("/dev/null"));
    assert_eq!(end_session(&leader), 1, "{said}");
    for pid in strangers {
        let line = format!("so it is not touched: {pid} ");
        assert!(said.contains(&line), "{said}");
    }
    // Perhaps they need it.
    fs::remove_dir_all(&run.folder).unwrap();
    assert!(run.is_gone(), "{said}");
}

/// A shell has started something and becomes the program that runs the tests.
/// For macOS both are the same process.
#[test]
fn what_was_there_before_the_tests_is_left_alone() {
    let script = "/bin/sleep 300 >/dev/null 2>&1 & exec \"$0\" /bin/sh -c 'echo ran'";
    let shell = in_a_session(script)
        .arg(TIDY)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let leader = proc::find_own_child(shell.id() as i32).unwrap();
    let output = shell.wait_with_output().unwrap();
    assert_eq!(end_session(&leader), 1);
    let said = String::from_utf8(output.stderr).unwrap();
    assert_eq!((output.status.code(), said.as_str()), (Some(0), ""));
}

#[test]
fn nothing_is_said_about_tests_that_are_clean() {
    // One ends by itself, but not at once.
    let script = "/bin/sleep 1 >/dev/null 2>&1 & echo ran";
    let mut tidy = Command::new(TIDY);
    let output = tidy.args(["/bin/sh", "-c", script]).output().unwrap();
    let said = String::from_utf8(output.stderr).unwrap();
    assert_eq!((output.status.code(), said.as_str()), (Some(0), ""));
    assert_eq!(output.stdout, b"ran\n");
}
