//! What a job is promised when it is asked to stop: that everything of it is
//! asked before anything is killed, that it has time to clean up, and that it
//! is only stopped for what it really does.

mod common;

use std::fs;
use std::process::Command;
use std::time::Duration;

use common::{Daemon, odd, shown, until};
use serde_json::{Value, json};
use testkit::end_child;

/// Signals sent to processes other than those in `not`, as (signal, pid).
fn signals(daemon: &Daemon) -> Vec<(i64, i64, String)> {
    let log = fs::read_to_string(daemon.folder.join("home/logs/signals.jsonl")).unwrap_or_default();
    let lines = log
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap());
    lines
        .filter(|l| l["sent"] == true)
        .map(|l| {
            let number = |key: &str| l[key].as_i64().unwrap();
            let name = l["name"].as_str().unwrap().to_owned();
            (number("signal"), number("pid"), name)
        })
        .collect()
}

#[test]
fn a_shell_has_time_for_the_commands_that_clean_up() {
    for gpu in ["no", "yes"] {
        let daemon = Daemon::new("cleanup");
        let script = "trap '/bin/sleep 2 && echo cleaned; exit 3' TERM
echo ready
/bin/sleep 30 & wait";
        let job = daemon.submit(&["--gpu", gpu], &["/bin/sh", "-c", script]);
        until("it is ready", || {
            daemon.read(&job, "attempt-1.log").contains("ready")
        });
        daemon.ask(&["cancel", &job]);
        assert_eq!(daemon.ask(&["wait", &job]).0, 120);
        let log = daemon.read(&job, "attempt-1.log");
        assert!(
            log.contains("cleaned"),
            "uses the GPU: {gpu}, output: {log:?}, signals: {:?}",
            signals(&daemon)
        );
    }
}

#[test]
fn what_is_stopped_after_its_creator_has_gone_has_a_proof_on_record() {
    // The command ends by itself and leaves something behind. When that is
    // stopped later, macOS may name launchd instead of its creator.
    let daemon = Daemon::new("proof");
    let seconds = odd("61.5");
    let script = format!("/bin/sleep {seconds} & /bin/sleep 1; exit 3");
    // It looks the same, but no job has started it.
    let mut other = Command::new("/bin/sleep").arg(&seconds).spawn().unwrap();
    let job = daemon.submit(&[], &["/bin/sh", "-c", &script]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 3);
    let left = shown(&format!("sleep {seconds}"));
    let untouched = other.try_wait().unwrap().is_none();
    let number = i64::from(other.id());
    end_child(other, "end of a test", &daemon.folder.join("signals"));
    assert!(untouched && left.len() == 1, "{left:?}");

    // What the supervisor has written down about itself and the command.
    let unique = |name: &str, who: &str| {
        let paper: Value = serde_json::from_str(&daemon.read(&job, name)).unwrap();
        let who = paper.pointer(who).expect("it names a process");
        who["unique"].as_u64().unwrap()
    };
    let supervisor = unique("attempt-1.start.json", "/value/supervisor");
    let command = unique("attempt-1.main.json", "/value");
    let log = fs::read_to_string(daemon.folder.join("home/logs/signals.jsonl")).unwrap();
    let line: Value = serde_json::from_str(&log).expect("one signal and no more");
    assert_eq!(
        (&line["name"], &line["sent"]),
        (&json!("sleep"), &json!(true))
    );
    assert_ne!(line["pid"], number);
    let named = line["parent"].as_u64().unwrap();
    assert!(named == command || named == 1, "{line}");
    assert_eq!(line["came_from"], json!([supervisor, command]), "{line}");
}

#[test]
fn nobody_is_killed_who_was_never_asked() {
    // A helper starts the worker and goes. The command itself does not listen.
    let daemon = Daemon::new("asked");
    let script = r#"import os, signal, subprocess, sys, time
signal.signal(signal.SIGTERM, signal.SIG_IGN)
worker = '''import signal, sys, time
def end(*_):
    open("asked", "w").close()
    sys.exit(0)
signal.signal(signal.SIGTERM, end)
time.sleep(40)'''
if os.fork() == 0:
    subprocess.Popen([sys.executable, "-c", worker])
    time.sleep(3)
    os._exit(0)
os.wait()
print("ready", flush=True)
time.sleep(40)"#;
    let job = daemon.submit(&[], &["/usr/bin/python3", "-c", script]);
    until("it is ready", || {
        daemon.read(&job, "attempt-1.log").contains("ready")
    });
    std::thread::sleep(Duration::from_secs(2));
    daemon.ask(&["cancel", &job]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 120);
    assert!(
        daemon.folder.join("asked").exists(),
        "killed without a word: {:?}",
        signals(&daemon)
    );
}

#[test]
fn memory_that_processes_share_is_not_counted_once_for_each() {
    // 100 MB in all: whoever is forked only reads what is there already.
    let daemon = Daemon::new("shared");
    let script = r#"import os, time
data = os.urandom(1 << 20) * 100
print("begins", flush=True)
time.sleep(2)
for _ in range(4):
    if os.fork() == 0:
        sum(data[i] for i in range(0, len(data), 4096))
        time.sleep(5)
        os._exit(0)
for _ in range(4): os.wait()"#;
    let job = daemon.submit(
        &["--mem", "200 MB", "--stop-above", "300 MB"],
        &["/usr/bin/python3", "-c", script],
    );
    let (code, answer) = daemon.ask(&["wait", &job]);
    assert_eq!(code, 0, "{answer}");
}

#[test]
fn a_job_over_its_own_limit_is_only_asked_even_if_its_folder_is_full() {
    use std::os::unix::fs::PermissionsExt;
    let daemon = Daemon::new("folder");
    let script = r#"import os, signal, time
signal.signal(signal.SIGTERM, lambda *_: print("asked", flush=True))
print("ready", flush=True)
while not os.path.exists("go"): time.sleep(0.1)
data = os.urandom(1 << 20) * 120
until = time.time() + 20
while time.time() < until: time.sleep(0.1)
print("done", flush=True)"#;
    let job = daemon.submit(
        &["--mem", "50 MB", "--stop-above", "80 MB"],
        &["/usr/bin/python3", "-c", script],
    );
    until("it is ready", || {
        daemon.read(&job, "attempt-1.log").contains("ready")
    });
    std::thread::sleep(Duration::from_secs(2));
    // The ledger still takes something, but no new file fits in here.
    let folder = daemon.file(&job, "");
    let allow = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o555);
    fs::write(daemon.folder.join("go"), "").unwrap();
    std::thread::sleep(Duration::from_secs(24));
    allow(0o755);
    let log = daemon.read(&job, "attempt-1.log");
    assert!(log.contains("asked"), "{log}");
    assert!(log.contains("done"), "{log}, {:?}", signals(&daemon));
}
