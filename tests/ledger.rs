//! The ledger is damaged in one place, and the scheduler starts again.

mod common;

use std::fs;

use common::{Daemon, left_alone, odd, shown, until};
use rusqlite::Connection;
use serde_json::json;

/// As after a proper end: everything is in the one file.
fn tidy_up(daemon: &Daemon) {
    let path = daemon.folder.join("home/ledger.db");
    let ledger = Connection::open(path).unwrap();
    let jobs: i64 = ledger
        .query_row("SELECT count(*) FROM jobs", [], |r| r.get(0))
        .unwrap();
    assert!(jobs > 0);
    drop(ledger);
    assert!(!daemon.folder.join("home/ledger.db-wal").exists());
}

fn submit_now(daemon: &Daemon, request: &str) -> (i32, serde_json::Value) {
    daemon.ask(&[
        "submit",
        "--mem",
        "0.01",
        "--gpu",
        "no",
        "--can-stop",
        "yes",
        "--request-id",
        request,
        "--",
        "/usr/bin/true",
    ])
}

#[test]
fn a_ledger_that_has_lost_its_end_is_not_used_as_if_nothing_had_happened() {
    let mut told = Vec::new();
    for damage in ["one wrong byte", "gone"] {
        let mut daemon = Daemon::new("end");
        let first = daemon.submit(&[], &["/usr/bin/true"]);
        assert_eq!(daemon.ask(&["wait", &first]).0, 0);
        daemon.crash();
        tidy_up(&daemon);
        daemon.start();
        let script = format!("echo x >> runs; sleep {}; exit 5", odd("12.5"));
        let runs = daemon.submit(&[], &["/bin/sh", "-c", &script]);
        until("it runs", || daemon.state(&runs) == "running");
        daemon.crash();
        let newest = daemon.folder.join("home/ledger.db-wal");
        if damage == "gone" {
            fs::remove_file(&newest).unwrap();
        } else {
            let mut data = fs::read(&newest).unwrap();
            data[32 + 24 + 200] ^= 1;
            fs::write(&newest, data).unwrap();
        }
        daemon.start();
        let (_, machine) = daemon.ask(&["machine"]);
        let (_, status) = daemon.ask(&["status", &runs]);
        let (code, answer) = submit_now(&daemon, "another");
        let (again, _) = submit_now(&daemon, "yet another");
        let there = daemon.file(&runs, "attempt-1.start.json").exists();
        if status["state"] != json!("running") || code != 0 {
            told.push(format!(
                "{damage}: alarms {}, job {runs} (its files are there: {there}): {status}, the next submission: {code} {answer}, the one after it: {again}",
                machine["alarms"]
            ));
        }
    }
    assert!(told.is_empty(), "{told:#?}");
}

#[test]
fn a_scheduler_that_cannot_use_its_ledger_repairs_it() {
    let mut daemon = Daemon::new("loop");
    let job = daemon.submit(&[], &["/usr/bin/true"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    daemon.crash();
    let ledger = Connection::open(daemon.folder.join("home/ledger.db")).unwrap();
    ledger
        .execute("UPDATE meta SET gpu_book = 'nonsense'", [])
        .unwrap();
    drop(ledger);
    // launchd starts it again whenever it has ended.
    let mut ends = Vec::new();
    for _ in 0..4 {
        daemon.launch();
        let mut code = None;
        until("it answers or ends", || {
            code = daemon.process.as_mut().unwrap().try_wait().unwrap();
            code.is_some() || daemon.run(&["machine"]).status.success()
        });
        match code {
            None => return,
            Some(code) => {
                daemon.process = None;
                ends.push(code.code());
            }
        }
    }
    let own = fs::read_to_string(daemon.folder.join("home/logs/scheduler.log")).unwrap();
    panic!("it never comes up, {ends:?}: {own}");
}

#[test]
fn what_a_job_has_left_behind_is_still_named_by_a_new_ledger() {
    let mut daemon = Daemon::new("behind");
    let sleeper = format!("sleep {}", odd("20.5"));
    // As most programs do: the child does not get our open files.
    let script = r#"import os, sys, time
if os.fork(): time.sleep(2); sys.exit(0)
os.closerange(3, 256)
os.execv("/bin/sleep", ["sleep", "20.5"])"#
        .replace("20.5", &sleeper[6..]);
    let job = daemon.submit(
        &["--can-stop", "no", "--gpu", "yes"],
        &["/usr/bin/python3", "-c", &script],
    );
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    let kinds = |daemon: &Daemon| daemon.ask(&["machine"]).1["alarms"].to_string();
    assert_eq!(left_alone(&daemon, &job).len(), 1);
    assert!(kinds(&daemon).contains("left_behind"));
    daemon.crash();
    fs::remove_file(daemon.folder.join("home/ledger.db")).unwrap();
    daemon.start();
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert_eq!(shown(&sleeper).len(), 1, "it is still there");
    let left = left_alone(&daemon, &job);
    assert!(
        left.len() == 1 && kinds(&daemon).contains("left_behind"),
        "left alone: {left:?}, alarms: {}",
        kinds(&daemon)
    );
    until("it has ended by itself", || shown(&sleeper).is_empty());
}

#[test]
fn a_retry_that_was_accepted_does_not_end_with_the_old_result() {
    let mut daemon = Daemon::new("retry");
    fs::write(
        daemon.folder.join("home/config.toml"),
        format!("{}gpu_slots = 1\n", common::CONFIG),
    )
    .unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    let again = daemon.submit(
        &["--gpu", "yes"],
        &["/bin/sh", "-c", "echo x >> tries; exit 7"],
    );
    assert_eq!(daemon.ask(&["wait", &again]).0, 7);
    let sleeper = format!("sleep {}", odd("9.5"));
    let first = daemon.submit(&["--gpu", "yes"], &["/bin/sh", "-c", &sleeper]);
    until("it runs", || daemon.state(&first) == "running");
    assert_eq!(daemon.ask(&["retry", &again]).1["state"], "queued");
    daemon.crash();
    fs::remove_file(daemon.folder.join("home/ledger.db")).unwrap();
    daemon.start();
    let (code, answer) = daemon.ask(&["wait", &again]);
    assert_eq!(
        fs::read_to_string(daemon.folder.join("tries")).unwrap(),
        "x\n"
    );
    assert_ne!(
        (code, &answer["state"]),
        (7, &json!("failed")),
        "as if the second run had failed: {answer}"
    );
}

#[test]
fn a_job_over_its_own_limit_is_not_killed_because_the_ledger_is_new() {
    let mut daemon = Daemon::new("limit");
    // It takes its time to put everything away once it is asked to end.
    let script = r#"import os, signal, sys, time
def end(*_):
    print("asked", flush=True)
    time.sleep(22)
    print("done", flush=True)
    sys.exit(0)
signal.signal(signal.SIGTERM, end)
print("ready", flush=True)
data = os.urandom(1 << 20) * 120
while True: time.sleep(0.1)"#;
    let job = daemon.submit(
        &["--mem", "50 MB", "--stop-above", "80 MB"],
        &["/usr/bin/python3", "-c", script],
    );
    let log = |daemon: &Daemon| daemon.read(&job, "attempt-1.log");
    until("it is asked to end", || log(&daemon).contains("asked"));
    daemon.crash();
    fs::remove_file(daemon.folder.join("home/ledger.db")).unwrap();
    daemon.start();
    let (_, answer) = daemon.ask(&["wait", &job]);
    let signals = daemon.folder.join("home/logs/signals.jsonl");
    let signals = fs::read_to_string(signals).unwrap_or_default();
    assert!(log(&daemon).contains("done"), "{answer}\n{signals}");
}
