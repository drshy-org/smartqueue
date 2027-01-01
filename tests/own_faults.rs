//! What becomes of the jobs if the program itself has a fault.

mod common;

use std::fs;
use std::process::{Command, Stdio};

use common::{Daemon, until};

/// An upgrade takes the program away for a few seconds.
#[test]
fn if_our_own_program_is_missing_for_a_moment_no_job_fails() {
    let mut daemon = Daemon::new("upgrade");
    daemon.crash();
    let copy = daemon.folder.join("program");
    fs::copy(env!("CARGO_BIN_EXE_smartqueue"), &copy).unwrap();
    let process = Command::new(&copy)
        .env("SMARTQUEUE_HOME", daemon.folder.join("home"))
        .current_dir(&daemon.folder)
        .arg("daemon")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    daemon.is_run_by(process);
    until("the scheduler answers", || {
        daemon.run(&["machine"]).status.success()
    });
    let away = daemon.folder.join("away");
    fs::rename(&copy, &away).unwrap();
    let jobs: Vec<_> = (0..12)
        .map(|_| daemon.submit(&[], &["/usr/bin/true"]))
        .collect();
    std::thread::sleep(std::time::Duration::from_secs(8));
    fs::rename(&away, &copy).unwrap();
    until("all have ended", || {
        jobs.iter().all(|job| {
            let state = daemon.state(job);
            state == "succeeded" || state == "failed"
        })
    });
    let (_, machine) = daemon.ask(&["machine"]);
    let failed: Vec<_> = jobs
        .iter()
        .filter(|job| daemon.state(job) == "failed")
        .collect();
    assert!(
        failed.is_empty(),
        "{} of {} failed: {}, alarms: {}",
        failed.len(),
        jobs.len(),
        daemon.ask(&["status", failed[0]]).1["reason"],
        machine["alarms"]
    );
}

/// A part of the ledger that no check looks at makes no sense.
#[test]
fn a_book_on_gpu_jobs_that_cannot_be_read_does_not_keep_the_scheduler_down() {
    let mut daemon = Daemon::new("book");
    let job = daemon.submit(&[], &["/usr/bin/true"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    daemon.crash();
    let ledger = rusqlite::Connection::open(daemon.folder.join("home/ledger.db")).unwrap();
    let changed = ledger
        .execute(
            "UPDATE meta SET gpu_book = replace(gpu_book, 'ceiling', 'ceilinq')",
            [],
        )
        .unwrap();
    assert_eq!(changed, 1);
    drop(ledger);
    let mut ends = Vec::new();
    // As launchd does it.
    for _ in 0..4 {
        daemon.launch();
        let mut answers = false;
        until("it answers or ends", || {
            answers = daemon.run(&["machine"]).status.success();
            let process = daemon.process.as_mut().unwrap();
            answers || process.try_wait().unwrap().is_some()
        });
        if answers {
            return;
        }
        let status = daemon.process.take().unwrap().wait().unwrap();
        ends.push(status.code());
    }
    let log = fs::read_to_string(daemon.folder.join("home/logs/scheduler.log")).unwrap();
    panic!("it ended every time: {ends:?}\n{log}");
}
