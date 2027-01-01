//! A scheduler of its own for each test, in a folder of its own. Nothing is
//! registered with launchd.

#![allow(dead_code)]

pub mod pretended;

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Once;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde_json::Value;
use smartqueue::mac::{proc, sys};
use smartqueue::name::HOME_ENV;
use testkit::{Family, RUN, end_child};

pub struct Daemon {
    pub folder: PathBuf,
    pub process: Option<Child>,
    /// All the schedulers that there have been, and their versions. Whoever was
    /// started by one of them says so for ever.
    schedulers: Vec<(u64, i32)>,
}

/// The machine is given less time to calm down than usual, and a full disk is
/// not what is tested here.
pub const CONFIG: &str = "calm_before_rerun = \"5s\"\ndisk_min = 1\n";

/// No command here takes half as long, not even on a slow Mac. Some of them wait
/// for a job for as long as it takes, and if that never ends, whoever reads about
/// it has to learn why.
const LIMIT: Duration = Duration::from_secs(180);

/// So many seconds, but as nobody else says it, not even another copy of these
/// tests that runs at the same time.
pub fn odd(seconds: &str) -> String {
    let id = u32::from_str_radix(&sys::random_id()[..7], 16).unwrap();
    format!("{seconds}{id:09}")
}

impl Daemon {
    pub fn new(tag: &str) -> Self {
        let mut daemon = Daemon::prepare(tag);
        daemon.start();
        daemon
    }

    /// Everything but the scheduler itself.
    fn prepare(tag: &str) -> Self {
        static SAY_IT: Once = Once::new();
        if std::env::var_os(RUN).is_none() {
            // Not with `eprintln`: that is only shown if the test fails.
            let text =
                "nobody ends what these tests leave if they are cut off, see docs/install.md";
            SAY_IT.call_once(|| drop(writeln!(io::stderr(), "{text}")));
        }
        let folder = std::env::temp_dir().join(format!("sq-{tag}-{}", &sys::random_id()[..6]));
        fs::create_dir_all(folder.join("home")).unwrap();
        fs::write(folder.join("home/config.toml"), CONFIG).unwrap();
        // As the shell says it, without links.
        let folder = fs::canonicalize(folder).unwrap();
        Daemon::in_folder(folder)
    }

    pub fn in_folder(folder: PathBuf) -> Self {
        Daemon {
            folder,
            process: None,
            schedulers: Vec::new(),
        }
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_smartqueue"));
        command
            .env("SMARTQUEUE_HOME", self.folder.join("home"))
            .current_dir(&self.folder);
        command
    }

    pub fn start(&mut self) {
        self.launch();
        until("the scheduler answers", || {
            self.run(&["list"]).status.success()
        });
    }

    /// Without waiting until it is ready.
    pub fn launch(&mut self) {
        let log = fs::File::options()
            .append(true)
            .create(true)
            .open(self.folder.join("log"))
            .unwrap();
        let mut command = if self.machine().exists() {
            self.scheduler_on_that_machine()
        } else {
            let mut command = self.command();
            command.arg("daemon");
            command
        };
        self.is_run_by(command.stderr(log).stdin(Stdio::null()).spawn().unwrap());
    }

    pub fn is_run_by(&mut self, process: Child) {
        let pid = process.id() as i32;
        let who = proc::find_own_child(pid).unwrap();
        // It may have ended already.
        let version = proc::find(pid).map_or(0, |p| p.version);
        self.schedulers.push((who.unique, version));
        self.process = Some(process);
    }

    pub fn crash(&mut self) {
        let process = self.process.take().unwrap();
        end_child(process, "crash it", &self.folder.join("signals"));
    }

    pub fn run(&self, args: &[&str]) -> Output {
        self.run_for(LIMIT, args)
            .unwrap_or_else(|late| panic!("{late}"))
    }

    /// What it says, or what has become of it if that takes too long. It is ended
    /// together with everything else when the test is over.
    fn run_for(&self, limit: Duration, args: &[&str]) -> Result<Output, String> {
        let mut command = self.command();
        command.args(args).stdin(Stdio::null());
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let child = command.spawn().unwrap();
        let pid = child.id() as i32;
        let (tell, told) = channel();
        std::thread::spawn(move || tell.send(child.wait_with_output()));
        if let Ok(output) = told.recv_timeout(limit) {
            return Ok(output.unwrap());
        }
        let what = match proc::find(pid) {
            Some(_) => "still runs",
            None => "has ended, but somebody else holds its output",
        };
        Err(format!("{args:?} (process {pid}) {what} after {limit:?}"))
    }

    /// Exit code and answer.
    pub fn ask(&self, args: &[&str]) -> (i32, Value) {
        let mut all = vec![args[0], "--json"];
        all.extend(&args[1..]);
        let output = self.run(&all);
        let answer = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|_| panic!("{args:?}: {}", String::from_utf8_lossy(&output.stderr)));
        (output.status.code().unwrap(), answer)
    }

    pub fn submit(&self, options: &[&str], command: &[&str]) -> String {
        let mut args = vec!["submit"];
        for usual in [["--mem", "0.01"], ["--gpu", "no"], ["--can-stop", "yes"]] {
            if !options.contains(&usual[0]) {
                args.extend(usual);
            }
        }
        args.extend(options);
        args.push("--");
        args.extend(command);
        let (code, answer) = self.ask(&args);
        assert_eq!(code, 0, "{answer}");
        answer["job"].to_string()
    }

    pub fn state(&self, job: &str) -> String {
        self.ask(&["status", job]).1["state"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// The schedulers with this folder, whatever they have started, and the
    /// commands of this test that are still busy.
    fn end_everything(&self) -> Vec<String> {
        let own = proc::find(std::process::id() as i32).unwrap().ident;
        let home = self.folder.join("home");
        let is_one = |p: &proc::Proc| {
            p.parent == own.unique
                && proc::variable(p.ident.pid, HOME_ENV).is_some_and(|h| home == *h)
        };
        let mut family = Family::new(&own, is_one).unwrap();
        for &(scheduler, version) in &self.schedulers {
            family = family.children_of(scheduler, version);
        }
        family.end("the test is over", &self.folder.join("signals"))
    }

    /// What the scheduler says about everything, and what it has logged.
    pub fn story(&self) -> String {
        // This may be said about a test that has failed, which must not fail twice.
        let ask = |what| match self.run_for(Duration::from_secs(20), &[what, "--json"]) {
            Ok(output) => String::from_utf8_lossy(&output.stdout).trim().to_owned(),
            Err(late) => late,
        };
        let log = fs::read_to_string(self.folder.join("log")).unwrap_or_default();
        let signals = fs::read_to_string(self.folder.join("home/logs/signals.jsonl"));
        format!(
            "list: {}\nmachine: {}\nlog:\n{log}signals:\n{}",
            ask("list"),
            ask("machine"),
            signals.unwrap_or_default()
        )
    }

    pub fn file(&self, job: &str, name: &str) -> PathBuf {
        self.folder.join("home/jobs").join(job).join(name)
    }

    pub fn read(&self, job: &str, name: &str) -> String {
        fs::read_to_string(self.file(job, name)).unwrap_or_default()
    }
}

impl Drop for Daemon {
    /// Jobs go on without their scheduler, and a test that has failed has not
    /// waited for them.
    fn drop(&mut self) {
        let has_failed = std::thread::panicking();
        // Whoever wants that has taken it away.
        let ended = self.process.as_mut().and_then(|p| p.try_wait().ok()?);
        if has_failed {
            // Whoever reads about the failure needs to know more than that.
            eprintln!("{}", self.story());
        }
        let mut left = self.end_everything();
        if left.is_empty()
            && let Some(process) = &mut self.process
            && !ends_soon(process)
        {
            left.push(format!(
                "the scheduler, process {}, which was not found",
                process.id()
            ));
        }
        if left.is_empty() {
            let _ = fs::remove_dir_all(&self.folder);
        }
        // To panic once more would end all the other tests as well.
        if has_failed && !left.is_empty() {
            eprintln!("still there: {left:?}");
        }
        if has_failed && let Some(status) = ended {
            eprintln!("the scheduler has ended by itself: {status}");
        }
        assert!(has_failed || left.is_empty(), "still there: {left:?}");
        assert!(
            has_failed || ended.is_none(),
            "the scheduler has ended by itself: {ended:?}"
        );
    }
}

fn ends_soon(process: &mut Child) -> bool {
    let limit = Instant::now() + Duration::from_secs(20);
    while matches!(process.try_wait(), Ok(None)) {
        if Instant::now() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

pub fn until(what: &str, mut done: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(40);
    while !done() {
        assert!(Instant::now() < limit, "waited too long: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// What `ps` shows of processes whose command line contains `text`.
pub fn shown(text: &str) -> Vec<String> {
    let output = Command::new("/bin/ps")
        .args(["-axo", "pid=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|l| l.contains(text))
        .map(str::to_owned)
        .collect()
}

/// What `status` says about processes that are not stopped: name and reason.
pub fn left_alone(daemon: &Daemon, job: &str) -> Vec<(String, String)> {
    let (_, answer) = daemon.ask(&["status", job]);
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    let list = answer["left_alone"].as_array().cloned().unwrap_or_default();
    list.iter()
        .map(|l| (text(&l["name"]), text(&l["why"])))
        .collect()
}
