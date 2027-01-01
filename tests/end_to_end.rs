//! The real program on the real machine: a scheduler in a folder of its own,
//! real supervisors, real commands. Nothing is registered with launchd.

mod common;

use std::fs;
use std::process::Stdio;
use std::time::Duration;

use common::{Daemon, left_alone, odd, shown, until};
use serde_json::Value;

#[test]
fn exit_codes_and_output_come_back() {
    let daemon = Daemon::new("codes");
    for (script, code, state, log) in [
        ("echo fine", 0, "succeeded", "fine\n"),
        ("echo bad >&2; exit 7", 7, "failed", "bad\n"),
        (
            "exec /usr/bin/python3 -c 'import signal; signal.raise_signal(15)'",
            143,
            "failed",
            "",
        ),
    ] {
        let job = daemon.submit(&[], &["/bin/sh", "-c", script]);
        let (got, answer) = daemon.ask(&["wait", &job]);
        assert_eq!(
            (got, answer["state"].as_str().unwrap()),
            (code, state),
            "{answer}"
        );
        assert_eq!(daemon.read(&job, "attempt-1.log"), log);
    }
    let job = daemon.submit(&[], &["no-such-program"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 125);
    let (_, machine) = daemon.ask(&["machine"]);
    assert_eq!(machine["alarms"], serde_json::json!([]), "{machine}");
}

#[test]
fn every_question_gets_an_answer() {
    // The scheduler hangs up right after answering, which used to be mistaken
    // for a scheduler that is not there.
    let daemon = Daemon::new("answers");
    let job = daemon.submit(&[], &["/usr/bin/true"]);
    daemon.ask(&["wait", &job]);
    for i in 0..300 {
        let output = daemon.run(&["status", &job]);
        assert!(
            output.status.success(),
            "number {i}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn the_same_request_runs_once() {
    let daemon = Daemon::new("once");
    let clients: Vec<_> = (0..10)
        .map(|_| {
            daemon
                .command()
                .args([
                    "submit",
                    "--json",
                    "--mem",
                    "0.01",
                    "--gpu",
                    "no",
                    "--can-stop",
                    "yes",
                ])
                .args([
                    "--request-id",
                    "same",
                    "--",
                    "/bin/sh",
                    "-c",
                    "echo x >> ran",
                ])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap()
        })
        .collect();
    for client in clients {
        let output = client.wait_with_output().unwrap();
        let answer: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(answer["job"], 1, "{answer}");
    }
    assert_eq!(daemon.ask(&["wait", "1"]).0, 0);
    assert_eq!(
        fs::read_to_string(daemon.folder.join("ran")).unwrap(),
        "x\n"
    );
}

#[test]
fn a_stopped_job_runs_again_in_the_same_surroundings() {
    let daemon = Daemon::new("again");
    let job = daemon.submit(
        &["--env", "SPECIAL=a b=c", "--cwd", "/usr"],
        &[
            "/bin/sh",
            "-c",
            "pwd; env | sort | grep -v SMARTQUEUE_JOB; sleep 30",
        ],
    );
    until("the first run prints", || {
        daemon.read(&job, "attempt-1.log").contains("SPECIAL")
    });
    daemon.ask(&["test-stop", &job]);
    until("the second run prints", || {
        daemon.read(&job, "attempt-2.log").contains("SPECIAL")
    });
    let first = daemon.read(&job, "attempt-1.log");
    assert!(
        first.starts_with("/usr\n") && first.contains("\nSPECIAL=a b=c\n"),
        "{first}"
    );
    assert_eq!(first, daemon.read(&job, "attempt-2.log"));
    daemon.ask(&["cancel", &job]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 120);
}

#[test]
fn stubborn_and_scattered_processes_are_all_stopped() {
    let daemon = Daemon::new("stubborn");
    // One child ignores the polite request, one lives in a session of its own.
    let mark = odd("61.25");
    let script = r#"import os, signal, subprocess, time
subprocess.Popen(["/bin/sleep", "61.25"], start_new_session=True)
subprocess.Popen(["/bin/sh", "-c", "trap '' TERM; while :; do sleep 0.2; done; echo 61.25"])
print("ready", flush=True)
time.sleep(61.25)"#
        .replace("61.25", &mark);
    let job = daemon.submit(&[], &["/usr/bin/python3", "-c", &script]);
    until("it is ready", || {
        daemon.read(&job, "attempt-1.log").contains("ready")
    });
    std::thread::sleep(Duration::from_millis(1500));
    daemon.ask(&["cancel", &job]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 120);
    let left = shown(&mark);
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_job_outlives_the_scheduler_and_is_not_started_twice() {
    let mut daemon = Daemon::new("outlive");
    let job = daemon.submit(
        &[],
        &["/bin/sh", "-c", "echo x >> ran; sleep 2; echo end; exit 5"],
    );
    until("it runs", || daemon.state(&job) == "running");
    for _ in 0..3 {
        daemon.crash();
        daemon.start();
        let (_, answer) = daemon.ask(&["test-rerun", &job]);
        assert_eq!(answer["code"], "still_running", "{answer}");
        assert_eq!(daemon.state(&job), "running");
    }
    assert_eq!(daemon.ask(&["wait", &job]).0, 5);
    assert_eq!(daemon.read(&job, "attempt-1.log"), "end\n");
    assert_eq!(
        fs::read_to_string(daemon.folder.join("ran")).unwrap(),
        "x\n"
    );
}

#[test]
fn a_job_that_ends_while_no_scheduler_runs_is_recorded() {
    let mut daemon = Daemon::new("missed");
    let job = daemon.submit(&[], &["/bin/sh", "-c", "sleep 1; exit 3"]);
    until("it runs", || daemon.state(&job) == "running");
    daemon.crash();
    until("it has ended", || {
        daemon.file(&job, "attempt-1.result.json").exists()
    });
    daemon.start();
    assert_eq!(daemon.ask(&["wait", &job]).0, 3);
}

#[test]
fn a_job_must_not_wait_for_another() {
    let daemon = Daemon::new("nested");
    let program = env!("CARGO_BIN_EXE_smartqueue");
    let home = daemon.folder.join("home");
    let home = format!("SMARTQUEUE_HOME={}", home.display());
    let job = daemon.submit(&["--env", &home], &[program, "wait", "--json", "1"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 123);
    assert!(daemon.read(&job, "attempt-1.log").contains("nested_wait"));
}

#[test]
fn what_a_very_short_command_leaves_behind_is_never_started_twice() {
    // The command is gone long before anybody looks at the list of processes,
    // and macOS hides the environment of `tail` and `sleep`. If macOS still
    // knows who started them, they are stopped, and else left alone. Either
    // way they are noticed, and there is no second copy as long as they live.
    let daemon = Daemon::new("short");
    let mut endings = [0, 0];
    for i in 0..6 {
        // One holds the lock, the other is one step further away.
        let sleeper = format!("sleep {}", odd(&format!("9.5{i}")));
        let script = if i % 2 == 0 {
            format!("/bin/{sleeper} &")
        } else {
            format!("(/bin/{sleeper} &) 9>&-")
        };
        let job = daemon.submit(&[], &["/bin/sh", "-c", &script]);
        until("its result is there", || {
            daemon.file(&job, "attempt-1.result.json").exists()
        });
        std::thread::sleep(Duration::from_millis(300));
        let (_, answer) = daemon.ask(&["status", &job]);
        assert_eq!(
            (answer["state"].as_str(), answer["processes"].as_u64()),
            (Some("running"), Some(1)),
            "{script}: {answer}"
        );
        let left = left_alone(&daemon, &job);
        assert!(
            left.iter()
                .all(|(n, why)| n == "sleep" && why.contains("nobody saw")),
            "{script}: {left:?}"
        );
        let (_, answer) = daemon.ask(&["test-rerun", &job]);
        assert_eq!(answer["code"], "still_running", "{script}: {answer}");
        assert_eq!(shown(&sleeper).len(), 1, "{script}");
        daemon.ask(&["cancel", &job]);
        if left.is_empty() {
            // It had ended by itself before anybody wanted to stop it.
            assert_eq!(daemon.ask(&["wait", &job]).0, 0, "{script}");
            assert_eq!(shown(&sleeper).len(), 0, "{script}");
        } else {
            std::thread::sleep(Duration::from_millis(500));
            assert_eq!(shown(&sleeper).len(), 1, "{script}");
            assert_eq!(daemon.state(&job), "stopping", "{script}");
        }
        endings[usize::from(!left.is_empty())] += 1;
    }
    println!("stopped: {}, left alone: {}", endings[0], endings[1]);
    until("the others have ended by themselves", || {
        (1..=6).all(|job| daemon.state(&job.to_string()) == "succeeded")
    });
}

#[test]
fn a_service_that_a_job_was_the_first_to_need_is_left_alone() {
    // The command asks for a service. As nobody has started it yet, a helper
    // does, and goes. By the time the job is cancelled others may use it.
    let daemon = Daemon::new("service");
    let script = r#"import os, subprocess, sys, time
if os.fork() == 0:
    time.sleep(1.5)
    service = "import time; time.sleep(5.25); open('served', 'w').close()"
    subprocess.Popen([sys.executable, "-c", service], start_new_session=True)
    time.sleep(1.5)
    os._exit(0)
os.wait()
print("ready", flush=True)
time.sleep(67.25)"#;
    let job = daemon.submit(&[], &["/usr/bin/python3", "-c", script]);
    until("it is ready", || {
        daemon.read(&job, "attempt-1.log").contains("ready")
    });
    until("somebody noticed", || !left_alone(&daemon, &job).is_empty());
    let (name, why) = left_alone(&daemon, &job).remove(0);
    assert!(why.contains("service"), "{name}: {why}");
    daemon.ask(&["cancel", &job]);
    until("the command itself is stopped", || {
        daemon.file(&job, "attempt-1.result.json").exists()
    });
    assert_eq!(daemon.ask(&["test-rerun", &job]).1["code"], "still_running");
    assert_eq!(daemon.ask(&["wait", &job]).0, 120);
    assert!(daemon.folder.join("served").exists(), "it was cut off");
    let log = fs::read_to_string(daemon.folder.join("home/logs/signals.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2, "supervisor and command only: {log}");
}

#[test]
fn a_shell_that_somebody_uses_is_never_stopped() {
    // The job starts a server, the server opens a terminal, as `tmux` does.
    let daemon = Daemon::new("terminal");
    let sleeper = format!("sleep {}", odd("8.75"));
    let script = r#"import os, pty, sys, time
if os.fork(): time.sleep(1.5); sys.exit(0)
os.setsid()
pid, fd = pty.fork()
if pid == 0: os.execv("/bin/sleep", ["sleep", "8.75"])
os.waitpid(pid, 0)
open("over", "w").close()"#
        .replace("8.75", &sleeper[6..]);
    let job = daemon.submit(&[], &["/usr/bin/python3", "-c", &script]);
    until("the command has ended", || {
        daemon.file(&job, "attempt-1.result.json").exists()
    });
    until("somebody noticed", || {
        let (_, answer) = daemon.ask(&["status", &job]);
        answer["reason"].as_str().unwrap().contains("left_alone")
    });
    let left = left_alone(&daemon, &job);
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.iter().all(|(_, why)| why.contains("terminal")));
    assert_eq!(shown(&sleeper).len(), 1);
    // Nothing is cleaned up as long as somebody may be using it.
    let (_, answer) = daemon.ask(&["test-rerun", &job]);
    assert_eq!(answer["code"], "still_running", "{answer}");
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    assert!(
        daemon.folder.join("over").exists(),
        "it was allowed to finish"
    );
    let log = fs::read_to_string(daemon.folder.join("home/logs/signals.jsonl"));
    assert_eq!(log.unwrap_or_default(), "", "nobody was signalled");
}

#[test]
fn a_job_ends_with_its_command_and_names_what_is_left() {
    // The command opens a terminal, as `tmux` does, and fails. The terminal
    // stays open much longer than a leftover is given to end by itself.
    let daemon = Daemon::new("ends");
    let sleeper = format!("sleep {}", odd("18.75"));
    let script = r#"import os, pty, sys, time
open("runs", "a").write("x")
if os.path.exists("over"): sys.exit(0)
if os.fork(): time.sleep(1.5); sys.exit(4)
os.setsid()
pid, fd = pty.fork()
if pid == 0: os.execv("/bin/sleep", ["sleep", "18.75"])
os.waitpid(pid, 0)
open("over", "w").close()"#
        .replace("18.75", &sleeper[6..]);
    let job = daemon.submit(&[], &["/usr/bin/python3", "-c", &script]);
    let (code, answer) = daemon.ask(&["wait", &job]);
    assert_eq!((code, answer["state"].as_str()), (4, Some("failed")));
    assert_eq!(shown(&sleeper).len(), 1, "nobody has touched it");
    let left = left_alone(&daemon, &job);
    assert_eq!(left.len(), 2, "{left:?}");
    assert!(left.iter().all(|(_, why)| why.contains("terminal")));

    // Not even a crash of the scheduler makes it forget them.
    let mut daemon = daemon;
    daemon.crash();
    daemon.start();
    until("they are named again", || {
        left_alone(&daemon, &job).len() == 2
    });
    let (_, answer) = daemon.ask(&["retry", &job]);
    assert_eq!(answer["state"], "queued", "{answer}");
    until("it says what it waits for", || {
        let (_, answer) = daemon.ask(&["status", &job]);
        answer["reason"].as_str().unwrap().contains("left behind")
    });
    let runs = || fs::read_to_string(daemon.folder.join("runs")).unwrap();
    assert_eq!((runs().as_str(), shown(&sleeper).len()), ("x", 1));
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    assert_eq!(runs(), "xx");
    assert!(daemon.folder.join("over").exists(), "it was cut off");
    let log = fs::read_to_string(daemon.folder.join("home/logs/signals.jsonl"));
    assert_eq!(log.unwrap_or_default(), "", "nobody was signalled");
}

#[test]
fn what_a_protected_job_leaves_behind_is_not_swept() {
    let daemon = Daemon::new("kept");
    let sleeper = format!("sleep {}", odd("16.5"));
    let script = format!("/bin/{sleeper} & sleep 1; exit 0");
    let job = daemon.submit(&["--can-stop", "no"], &["/bin/sh", "-c", &script]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    assert_eq!(shown(&sleeper).len(), 1, "it is still there");
    let left = left_alone(&daemon, &job);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(left[0].1.contains("not to be stopped"), "{left:?}");
    until("it is gone", || left_alone(&daemon, &job).is_empty());
    assert_eq!(shown(&sleeper).len(), 0, "before it is gone");
}

#[test]
fn stopping_a_job_does_not_close_the_terminal_that_somebody_uses() {
    // As before, but the command still runs when the job is cancelled. And in
    // the terminal somebody has started a program that detached itself.
    let daemon = Daemon::new("window");
    let sleeper = format!("sleep {}", odd("5.75"));
    let script = r#"import os, pty, subprocess, sys, time
if os.fork(): time.sleep(66.25)
os.setsid()
pid, fd = pty.fork()
if pid == 0:
    if os.fork() == 0:
        late = "import time; time.sleep(7); open('late', 'w').close()"
        subprocess.Popen([sys.executable, "-c", late], start_new_session=True)
        os._exit(0)
    os.execv("/bin/sleep", ["sleep", "5.75"])
os.waitpid(pid, 0)
open("over", "w").close()"#
        .replace("5.75", &sleeper[6..]);
    let job = daemon.submit(&[], &["/usr/bin/python3", "-c", &script]);
    until("the terminal is open", || shown(&sleeper).len() == 1);
    std::thread::sleep(Duration::from_millis(500));
    daemon.ask(&["cancel", &job]);
    until("the command itself is stopped", || {
        daemon.file(&job, "attempt-1.result.json").exists()
    });
    assert_eq!(shown(&sleeper).len(), 1, "its window is still open");
    assert_eq!(daemon.ask(&["wait", &job]).0, 120);
    for file in ["over", "late"] {
        assert!(daemon.folder.join(file).exists(), "{file}: cut off");
    }
    // The supervisor and the command, nobody else.
    let log = fs::read_to_string(daemon.folder.join("home/logs/signals.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 2, "{log}");
}

#[test]
fn a_protected_job_is_not_stopped_to_save_memory() {
    let daemon = Daemon::new("protected");
    let job = daemon.submit(&["--can-stop", "no"], &["/bin/sleep", "2"]);
    until("it runs", || daemon.state(&job) == "running");
    let (_, answer) = daemon.ask(&["test-stop", &job]);
    assert_eq!(answer["code"], "may_not_be_stopped", "{answer}");
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
}

#[test]
fn a_job_without_its_files_fails_instead_of_hanging() {
    let daemon = Daemon::new("nofiles");
    let job = daemon.submit(&[], &["/usr/bin/false"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 1);
    fs::remove_dir_all(daemon.folder.join("home/jobs").join(&job)).unwrap();
    daemon.ask(&["retry", &job]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 125);
}

#[test]
fn the_end_of_a_job_is_noticed_at_once() {
    let daemon = Daemon::new("prompt");
    let mut late = Vec::new();
    for _ in 0..3 {
        let job = daemon.submit(&[], &["/bin/sleep", "1.3"]);
        assert_eq!(daemon.ask(&["wait", &job]).0, 0);
        let (_, answer) = daemon.ask(&["status", &job]);
        let result: Value =
            serde_json::from_str(&daemon.read(&job, "attempt-1.result.json")).unwrap();
        late.push(answer["updated_at"].as_i64().unwrap() - result["ended_at"].as_i64().unwrap());
    }
    // Without being told, the scheduler looks once a second.
    late.sort_unstable();
    assert!(late[1] < 250, "{late:?} ms");
}
