//! macOS has no room for another process for longer than a minute.

mod common;

use std::fs;
use std::process::{Command, Stdio};

use common::Daemon;

#[test]
fn a_command_that_never_got_a_process_has_not_failed() {
    let mut daemon = Daemon::new("crowded");
    // With so little room on the disk nothing starts by itself, so only the
    // files of the job are there.
    let config = daemon.folder.join("home/config.toml");
    let disk = smartqueue::mac::disk::space(&config).unwrap();
    let most = disk.total_mb / 1024 * 8 / 10;
    assert!(disk.free_mb / 1024 < most, "this disk is too empty");
    fs::write(&config, format!("disk_min = {most}\n")).unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    let job = daemon.submit(&[], &["/usr/bin/touch", "it-ran"]);
    assert_eq!(daemon.state(&job), "queued");
    daemon.crash();

    // What a scheduler does next: it makes this run the current one and starts
    // a supervisor. That was the last process that there was room for. The
    // limit only counts for what this one process wants to start.
    fs::write(daemon.file(&job, "current"), "1").unwrap();
    let status = Command::new("/bin/sh")
        .args(["-c", "ulimit -u 1; exec \"$0\" run-attempt \"$1\" 1 100"])
        .args([env!("CARGO_BIN_EXE_smartqueue"), &job])
        .env("SMARTQUEUE_HOME", daemon.folder.join("home"))
        .stdin(Stdio::null())
        .status()
        .unwrap();
    let files: Vec<_> = fs::read_dir(daemon.folder.join("home/jobs").join(&job))
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    let result = daemon.read(&job, "attempt-1.result.json");
    println!("exit {status:?}, files {files:?}, result {result}");
    assert!(!daemon.folder.join("it-ran").exists());

    fs::write(&config, common::CONFIG).unwrap();
    let _ = fs::copy(&config, daemon.folder.join("home/config.applied.toml"));
    // Such a run does not count, see `reconcile`.
    assert!(
        result.contains("\"kind\":\"no_room\""),
        "the job is over although nobody has ever tried its command: {result}"
    );
}
