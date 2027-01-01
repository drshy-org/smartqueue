//! A scheduler of its own for each test, in a folder of its own. Nothing is
//! registered with launchd.

#![allow(dead_code)]

pub mod pretended;

use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Once;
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
        self.command().args(args).output().unwrap()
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
        let list = self.run(&["list", "--json"]);
        let log = fs::read_to_string(self.folder.join("log")).unwrap_or_default();
        let signals = fs::read_to_string(self.folder.join("home/logs/signals.jsonl"));
        format!(
            "list: {}\nlog:\n{log}signals:\n{}",
            String::from_utf8_lossy(&list.stdout),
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
        let left = self.end_everything();
        if left.is_empty() {
            if let Some(mut process) = self.process.take() {
                let _ = process.wait();
            }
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
