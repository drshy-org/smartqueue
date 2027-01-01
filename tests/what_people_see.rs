//! What people and programs are told, above all when something is wrong.

mod common;

use std::fs;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use common::{Daemon, until};
use serde_json::{Value, json};

const USUAL: [&str; 6] = ["--mem", "0.01", "--gpu", "no", "--can-stop", "yes"];

fn submit<'a>(options: &[&'a str], command: &[&'a str]) -> Vec<&'a str> {
    let mut args = vec!["submit"];
    args.extend(USUAL);
    args.extend(options);
    args.push("--");
    args.extend(command);
    args
}

/// It has to be told that the submission is too large. "The scheduler does not
/// answer, try again with the same request id" makes it try for ever.
#[test]
fn a_submission_that_is_too_large_is_called_too_large() {
    let daemon = Daemon::new("large");
    // Short enough for macOS, but each of these takes two bytes in JSON.
    let quotes = "\"".repeat(600_000);
    let (_, answer) = daemon.ask(&submit(&[], &["/usr/bin/true", &quotes]));
    assert_eq!(answer["code"], "bad_value", "{answer}");
}

/// The very same submission is not "different" because somebody has given the
/// job more memory since then.
#[test]
fn a_submission_stays_the_same_after_a_retry_with_more_memory() {
    let daemon = Daemon::new("again");
    let args = submit(&["--request-id", "nightly"], &["/usr/bin/false"]);
    let (code, answer) = daemon.ask(&args);
    assert_eq!(code, 0, "{answer}");
    assert_eq!(daemon.ask(&["wait", "1"]).0, 1);
    assert_eq!(daemon.ask(&["retry", "1", "--mem", "0.5"]).0, 0);
    until("it has run again", || {
        let (_, answer) = daemon.ask(&["status", "1"]);
        answer["attempt"] == 2 && answer["finished"] == true
    });
    let (code, answer) = daemon.ask(&args);
    assert_eq!((code, &answer["job"]), (0, &json!(1)), "{answer}");
}

/// If the folder has gone since then, whoever sends a request again because the
/// answer got lost still has to hear that it was accepted.
#[test]
fn a_known_request_is_known_even_without_its_folder() {
    let daemon = Daemon::new("moved");
    let (before, after) = (daemon.folder.join("one"), daemon.folder.join("two"));
    fs::create_dir(&before).unwrap();
    let args = submit(&["--cwd", "one", "--request-id", "x"], &["/usr/bin/true"]);
    assert_eq!(daemon.ask(&args).0, 0);
    assert_eq!(daemon.ask(&["wait", "1"]).0, 0);
    fs::rename(before, after).unwrap();
    let (code, answer) = daemon.ask(&args);
    assert_eq!((code, &answer["job"]), (0, &json!(1)), "{answer}");
}

/// One client that reads slowly must not hold up the only thread that watches
/// the memory and stops jobs.
#[test]
fn a_client_that_reads_slowly_holds_up_nobody() {
    let daemon = Daemon::new("slow");
    let long = "x".repeat(20_000);
    for _ in 0..20 {
        daemon.submit(&[], &["/usr/bin/true", &long]);
    }
    until("all are done", || {
        daemon.ask(&["list"]).1["totals"]["succeeded"] == 20
    });
    let script = "import os, time\n\
                  while not os.path.exists('go'): time.sleep(0.1)\n\
                  x = b'x' * 120_000_000\n\
                  time.sleep(600)";
    let job = daemon.submit(
        &["--mem", "50 MB", "--stop-above", "80 MB"],
        &["/usr/bin/python3", "-c", script],
    );
    until("it runs", || daemon.state(&job) == "running");

    let mut slow = UnixStream::connect(daemon.folder.join("home/smartqueue.sock")).unwrap();
    slow.write_all(b"{\"protocol\":1,\"version\":\"x\",\"request\":{\"op\":\"list\",\"state\":null,\"limit\":null}}\n")
        .unwrap();
    let reader = std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs(12);
        let mut some = [0; 2_048];
        while Instant::now() < end && slow.read(&mut some).is_ok_and(|n| n > 0) {
            std::thread::sleep(Duration::from_millis(300));
        }
    });
    std::thread::sleep(Duration::from_millis(500));
    // Now it uses more than its limit, so it has to be stopped in a second.
    fs::write(daemon.folder.join("go"), "").unwrap();
    std::thread::sleep(Duration::from_secs(8));
    let stopped = daemon.file(&job, "attempt-1.stop.json").exists();
    reader.join().unwrap();
    until("it is stopped after all", || {
        daemon.state(&job) == "gave_up"
    });
    assert!(stopped, "nobody looked at the memory for 8 seconds");
}

/// Whoever reads the output of `wait` may stop reading at any time, as `head`
/// and `grep -q` do. The exit code is still the one of the job.
#[test]
fn wait_says_how_the_job_ended_even_if_nobody_reads_the_text() {
    let daemon = Daemon::new("pipe");
    let job = daemon.submit(&[], &["/usr/bin/true"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    let (reader, writer) = UnixStream::pair().unwrap();
    drop(reader);
    let status = daemon
        .command()
        .args(["wait", &job])
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(0));
}

/// With every update another scheduler takes over, and jobs do not notice. So
/// whoever waits for one must not be told that nobody knows.
#[test]
fn wait_goes_on_with_the_next_scheduler() {
    let mut daemon = Daemon::new("next");
    let job = daemon.submit(&[], &["/bin/sh", "-c", "sleep 4; exit 7"]);
    let wait = |more: &[&str]| {
        let mut command = daemon.command();
        command.args(["wait", &job, "--json"]).args(more);
        command.stdout(Stdio::piped()).spawn().unwrap()
    };
    let waiting = [wait(&[]), wait(&["--timeout", "50"])];
    let short = wait(&["--timeout", "2"]);
    thread::sleep(Duration::from_secs(1));
    daemon.crash();
    // That one has no more time.
    let output = short.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(123));
    daemon.start();
    for process in waiting {
        let output = process.wait_with_output().unwrap();
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(output.status.code(), Some(7), "{answer}");
        assert_eq!(answer["state"], "failed");
    }
    // If there is none from the beginning, that is said at once.
    daemon.crash();
    let begun = Instant::now();
    assert_eq!(daemon.run(&["wait", &job]).status.code(), Some(123));
    assert!(begun.elapsed() < Duration::from_secs(2));
}

/// `wait "$JOB"` after a submission that was refused. 2 is what many programs
/// return themselves, so it looks as if the job had failed.
#[test]
fn wait_without_a_job_is_not_taken_for_a_failed_job() {
    let daemon = Daemon::new("empty");
    let job = daemon.submit(&[], &["/bin/sh", "-c", "exit 2"]);
    let failed = daemon.run(&["wait", &job]).status.code();
    assert_eq!(failed, Some(2));
    for nothing in ["", "null"] {
        let code = daemon.run(&["wait", nothing]).status.code();
        assert_ne!(code, failed, "wait {nothing:?}");
    }
}

/// With `--json` a program gets a code for every mistake, also for this one.
#[test]
fn a_missing_field_has_a_code_of_its_own() {
    let daemon = Daemon::new("field");
    let args = ["submit", "--json", "--gpu", "no", "--can-stop", "yes"];
    let output = daemon.run(&[&args[..], &["--", "/usr/bin/true"]].concat());
    let text = String::from_utf8(output.stdout).unwrap();
    let answer: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    assert_eq!(answer["code"], "missing_field", "it said {text:?}");
}

/// The ledger was written by a newer version. Trying again "in a few seconds"
/// never helps; somebody has to put the newer version back.
#[test]
fn a_ledger_of_a_newer_version_is_named_as_the_reason() {
    let mut daemon = Daemon::new("newer");
    daemon.submit(&[], &["/usr/bin/true"]);
    daemon.ask(&["wait", "1"]);
    daemon.crash();
    let ledger = rusqlite::Connection::open(daemon.folder.join("home/ledger.db")).unwrap();
    ledger.execute("UPDATE meta SET schema = 99", []).unwrap();
    drop(ledger);
    let before = fs::read(daemon.folder.join("home/ledger.db")).unwrap();
    daemon.launch();
    until("it says why", || {
        daemon.ask(&["status", "1"]).1["code"] == "daemon_too_old"
    });
    let after = fs::read(daemon.folder.join("home/ledger.db")).unwrap();
    assert!(before == after, "the ledger is left as it is");
}

/// The output of an earlier run is still there and can be asked for.
#[test]
fn the_log_of_an_earlier_run_can_be_asked_for() {
    let daemon = Daemon::new("runs");
    let job = daemon.submit(&[], &["/bin/sh", "-c", "date >> n; wc -l < n; exit 1"]);
    daemon.ask(&["wait", &job]);
    daemon.ask(&["retry", &job]);
    daemon.ask(&["wait", &job]);
    let output = daemon.run(&["logs", &job, "1"]);
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(text.contains("attempt-1.log"), "{text:?}");
}

/// Who has waited longest, how long, and how often it was passed over; and in
/// which order jobs start.
#[test]
fn the_overview_names_the_order_and_who_was_passed_over() {
    let daemon = Daemon::new("overview");
    let (_, machine) = daemon.ask(&["machine"]);
    let most = machine["total_gb"].as_f64().unwrap() - machine["reserve_gb"].as_f64().unwrap();
    daemon.submit(&["--mem", &format!("{}", most - 0.1)], &["/usr/bin/true"]);
    let text = String::from_utf8(daemon.run(&["status"]).stdout).unwrap();
    let (_, list) = daemon.ask(&["status"]);
    let longest = &list["longest_waiting"];
    assert_eq!(longest["job"], 1, "{list}");
    assert!(longest["passed_over"].is_number(), "{longest}");
    assert!(text.contains("turns"), "{text}");
}

/// The settings in use are not forced to the drive by `reload`, so after a
/// power failure the file may be empty. That must not count as "all as usual".
#[test]
fn an_empty_copy_of_the_settings_is_noticed() {
    let mut daemon = Daemon::new("blank");
    let config = daemon.folder.join("home/config.toml");
    fs::write(&config, format!("{}reserve = \"25%\"\n", common::CONFIG)).unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    daemon.crash();
    fs::write(daemon.folder.join("home/config.applied.toml"), "").unwrap();
    daemon.start();
    let (_, machine) = daemon.ask(&["machine"]);
    assert_eq!(
        machine["alarms"][0]["kind"], "config",
        "reserve is {} GB and nobody is told: {machine}",
        machine["reserve_gb"]
    );
}

/// The shell stands in a folder that somebody has removed. Then nobody knows
/// where the job should run, and `/` is certainly wrong.
#[test]
fn nothing_is_submitted_from_a_folder_that_is_gone() {
    let daemon = Daemon::new("gone");
    let script = "mkdir gone && cd gone && rmdir ../gone && exec \"$0\" \"$@\"";
    let mut args = submit(&["--json"], &["/bin/pwd"]);
    let submitted = |args: &[&str]| {
        let mut command = std::process::Command::new("/bin/sh");
        command
            .args(["-c", script, env!("CARGO_BIN_EXE_smartqueue")])
            .args(args)
            .env("SMARTQUEUE_HOME", daemon.folder.join("home"))
            .current_dir(&daemon.folder);
        let output = command.output().unwrap();
        let answer: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        (output.status.code(), answer)
    };
    let (code, answer) = submitted(&args);
    assert_eq!((code, &answer["code"]), (Some(2), &json!("bad_value")));
    let folder = daemon.folder.to_string_lossy().into_owned();
    args.splice(1..1, ["--cwd", &folder]);
    let (code, answer) = submitted(&args);
    assert_eq!((code, &answer["cwd"]), (Some(0), &json!(folder)));
}

/// A variable that cannot be passed on is named.
#[test]
fn whoever_loses_a_variable_is_told_which() {
    use std::os::unix::ffi::OsStrExt;
    let daemon = Daemon::new("bytes");
    let value = std::ffi::OsStr::from_bytes(b"a\xffb");
    let output = daemon
        .command()
        .args(submit(&["--json"], &["/usr/bin/true"]))
        .env("STRANGE", value)
        .output()
        .unwrap();
    let answer: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let notes = answer["notes"].to_string();
    assert!(notes.contains("STRANGE"), "{answer}");
}

/// Two hundred jobs with long commands would otherwise be hundreds of MB.
#[test]
fn a_list_does_not_repeat_long_commands() {
    let daemon = Daemon::new("long");
    let long = "x".repeat(200_000);
    let job = daemon.submit(&[], &["/usr/bin/true", &long]);
    let (_, list) = daemon.ask(&["list"]);
    assert!(list.to_string().len() < 5_000, "{list}");
    let (_, one) = daemon.ask(&["status", &job]);
    assert_eq!(one["command"][1], long.as_str());
}
