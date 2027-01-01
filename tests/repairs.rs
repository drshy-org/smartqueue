//! What the scheduler does if something of its own is damaged, missing, too
//! big or too old.

mod common;

use std::fs;

use common::{Daemon, odd, until};
use serde_json::json;

const DAY_MS: i64 = 86_400_000;

fn alarms(daemon: &Daemon) -> Vec<String> {
    let (_, machine) = daemon.ask(&["machine"]);
    let alarms = machine["alarms"].as_array().unwrap().iter();
    alarms
        .map(|a| a["kind"].as_str().unwrap().to_owned())
        .collect()
}

/// Wait until it has ended by itself, and say how.
fn end(daemon: &mut Daemon) -> Option<i32> {
    let mut process = daemon.process.take().unwrap();
    until("the scheduler ends", || {
        process.try_wait().unwrap().is_some()
    });
    process.wait().unwrap().code()
}

#[test]
fn a_ledger_that_is_gone_or_damaged_is_put_together_again() {
    for damage in ["gone", "empty", "nonsense"] {
        let mut daemon = Daemon::new(damage);
        let ledger = daemon.folder.join("home/ledger.db");
        let sleeper = format!("sleep {}", odd("6.25"));
        let good = daemon.submit(&[], &["/usr/bin/true"]);
        let bad = daemon.submit(&[], &["/bin/sh", "-c", "exit 7"]);
        assert_eq!(daemon.ask(&["wait", &good]).0, 0);
        assert_eq!(daemon.ask(&["wait", &bad]).0, 7);
        let script = format!("echo x >> runs; {sleeper}; exit 5");
        let runs = daemon.submit(&["--gpu", "yes"], &["/bin/sh", "-c", &script]);
        until("it runs", || daemon.folder.join("runs").exists());
        // Only one GPU job may run after this start, so this one waits.
        fs::write(
            daemon.folder.join("home/config.toml"),
            format!("{}gpu_slots = 1\n", common::CONFIG),
        )
        .unwrap();
        assert_eq!(daemon.ask(&["reload"]).0, 0);
        let waits = daemon.submit(
            &["--gpu", "yes", "--request-id", "patient"],
            &["/bin/sh", "-c", "echo waited >> runs"],
        );
        assert_eq!(daemon.state(&waits), "queued");

        daemon.crash();
        match damage {
            "gone" => fs::remove_file(&ledger).unwrap(),
            "empty" => fs::write(&ledger, "").unwrap(),
            _ => {
                // Both, because SQLite repairs the one with the other.
                let newest = daemon.folder.join("home/ledger.db-wal");
                assert!(newest.exists());
                for file in [&ledger, &newest] {
                    fs::write(file, vec![b'x'; 50_000]).unwrap();
                }
            }
        }
        daemon.start();
        assert!(alarms(&daemon).contains(&"ledger_rebuilt".into()));
        assert_eq!(daemon.state(&good), "succeeded", "{damage}");
        let (_, answer) = daemon.ask(&["status", &bad]);
        assert_eq!(
            (&answer["state"], &answer["exit_code"]),
            (&json!("failed"), &json!(7))
        );
        assert_eq!(daemon.state(&runs), "running", "{damage}");
        // Nobody can say whether it was cancelled long ago.
        let (code, answer) = daemon.ask(&["wait", &waits]);
        assert_eq!((code, &answer["state"]), (122, &json!("interrupted")));

        // The one that was running has not noticed anything.
        assert_eq!(daemon.ask(&["wait", &runs]).0, 5);
        let ran = || fs::read_to_string(daemon.folder.join("runs")).unwrap();
        assert_eq!(ran(), "x\n", "{damage}");
        // The same request is still the same job, and goes on if told to.
        let again = daemon.submit(
            &["--gpu", "yes", "--request-id", "patient"],
            &["/bin/sh", "-c", "echo waited >> runs"],
        );
        assert_eq!(again, waits);
        daemon.ask(&["retry", &waits]);
        assert_eq!(daemon.ask(&["wait", &waits]).0, 0);
        assert_eq!(ran(), "x\nwaited\n");
        let next: i64 = daemon.submit(&[], &["/usr/bin/true"]).parse().unwrap();
        assert_eq!(next, waits.parse::<i64>().unwrap() + 1);
        let kept = fs::read_dir(daemon.folder.join("home"))
            .unwrap()
            .filter(|e| {
                let name = e.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("ledger.broken-")
            });
        // At least what was in front of it.
        assert!(kept.count() > 0, "{damage}");
    }
}

#[test]
fn a_ledger_that_is_deleted_while_it_is_used_is_noticed() {
    let mut daemon = Daemon::new("deleted");
    let sleeper = format!("sleep {}", odd("4.25"));
    let script = format!("echo x >> runs; {sleeper}; exit 5");
    let job = daemon.submit(&[], &["/bin/sh", "-c", &script]);
    until("it runs", || daemon.folder.join("runs").exists());
    fs::remove_file(daemon.folder.join("home/ledger.db")).unwrap();
    // It ends without having promised anything.
    let refused = daemon.run(&[
        "submit",
        "--mem",
        "1",
        "--gpu",
        "no",
        "--can-stop",
        "yes",
        "--",
        "/usr/bin/true",
    ]);
    assert!(!refused.status.success());
    assert_eq!(end(&mut daemon), Some(1));
    daemon.start();
    assert_eq!(daemon.ask(&["wait", &job]).0, 5);
    let ran = fs::read_to_string(daemon.folder.join("runs")).unwrap();
    assert_eq!(ran, "x\n");
}

#[test]
fn old_jobs_and_too_many_logs_are_deleted() {
    let mut daemon = Daemon::new("tidy");
    let settings = format!("{}log_total = \"100 MB\"\n", common::CONFIG);
    fs::write(daemon.folder.join("home/config.toml"), settings).unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    let print = |mb: u32| {
        let script = format!("head -c {}000000 /dev/zero | tr '\\0' x", mb);
        let job = daemon.submit(&[], &["/bin/sh", "-c", &script]);
        assert_eq!(daemon.ask(&["wait", &job]).0, 0);
        job
    };
    let (ancient, first, second, third) = (print(1), print(40), print(40), print(40));
    let running = daemon.submit(&[], &["/bin/sh", "-c", "echo here; sleep 30"]);
    until("it runs", || daemon.state(&running) == "running");
    daemon.crash();
    let ledger = rusqlite::Connection::open(daemon.folder.join("home/ledger.db")).unwrap();
    // The running one as well: what counts is that it has not ended.
    let changed = ledger
        .execute(
            "UPDATE jobs SET updated_at = updated_at - ?1 WHERE job_id IN (?2, ?3)",
            rusqlite::params![31 * DAY_MS, ancient, running],
        )
        .unwrap();
    assert_eq!(changed, 2);
    drop(ledger);
    daemon.start();
    let folder = |job: &str| daemon.folder.join("home/jobs").join(job);
    let log = |job: &str| folder(job).join("attempt-1.log").exists();
    until("the old one is gone", || {
        daemon.ask(&["status", &ancient]).1["code"] == "not_found"
    });
    assert!(!folder(&ancient).exists());
    assert!(log(&running) && log(&second) && log(&third));
    assert!(!log(&first), "the logs took too much space");
    assert!(folder(&first).join("spec.json").exists());
    assert_eq!(daemon.state(&first), "succeeded");
    let (code, _) = daemon.ask(&["cancel", &running]);
    assert_eq!(code, 0);
}

#[test]
fn whoever_crashes_again_and_again_says_so() {
    let mut daemon = Daemon::new("again");
    let sleeper = format!("sleep {}", odd("5.5"));
    let script = format!("echo x >> runs; {sleeper}");
    let job = daemon.submit(&[], &["/bin/sh", "-c", &script]);
    until("it runs", || daemon.folder.join("runs").exists());
    assert_eq!(alarms(&daemon), Vec::<String>::new());
    for _ in 0..3 {
        daemon.crash();
        daemon.start();
    }
    assert_eq!(alarms(&daemon), ["scheduler_crashes"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    let ran = fs::read_to_string(daemon.folder.join("runs")).unwrap();
    assert_eq!(ran, "x\n");
    let own = fs::read_to_string(daemon.folder.join("home/logs/scheduler.log")).unwrap();
    assert_eq!(own.matches(" started, process ").count(), 4, "{own}");
    // Room for the ledger has been set aside.
    until("there is a spare", || {
        daemon.folder.join("home/spare").exists()
    });
}

#[test]
fn whoever_asks_for_a_log_that_was_deleted_is_told_so() {
    let daemon = Daemon::new("nolog");
    let settings = format!("{}log_total = \"100 MB\"\n", common::CONFIG);
    fs::write(daemon.folder.join("home/config.toml"), settings).unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    let job = daemon.submit(&[], &["/bin/sh", "-c", "echo the only copy; exit 3"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 3);
    let before = daemon.run(&["logs", &job]);
    assert!(String::from_utf8_lossy(&before.stdout).contains("the only copy"));
    // As the clean-up does it, see `clean::clean`.
    fs::remove_file(daemon.file(&job, "attempt-1.log")).unwrap();
    let after = daemon.run(&["logs", &job]);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&after.stdout),
        String::from_utf8_lossy(&after.stderr)
    );
    let (_, answer) = daemon.ask(&["logs", &job]);
    assert!(
        !after.status.success() || said.contains("deleted"),
        "exit code {:?}, and all it says is: {said}as JSON: {answer}",
        after.status.code()
    );
}

/// The command ends while its result cannot be stored, as on a full disk. What
/// it has left behind goes on writing.
#[test]
fn a_log_stays_short_even_while_the_result_cannot_be_stored() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let daemon = Daemon::new("stuck");
    let file = daemon.folder.join("home/config.toml");
    fs::write(&file, format!("{}log_max = \"2 MB\"\n", common::CONFIG)).unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    // Nothing new fits into its folder from then on.
    let place = daemon.folder.join("home/jobs/1");
    let ready = daemon.folder.join("ready");
    let script = format!(
        "sleep 2; chmod 500 {}; (i=0; while [ $i -lt 40 ]; do head -c 500000 /dev/zero | \
         tr '\\0' x; i=$((i+1)); sleep 0.1; done; touch {}; exec sleep 20) & sleep 2.5",
        place.display(),
        ready.display()
    );
    let job = daemon.submit(&[], &["/bin/sh", "-c", &script]);
    assert_eq!(job, "1");
    until("the child has written everything", || ready.exists());
    std::thread::sleep(std::time::Duration::from_millis(2_500));
    let taken = fs::metadata(daemon.file(&job, "attempt-1.log"))
        .unwrap()
        .blocks()
        * 512;
    let state = daemon.ask(&["status", &job]).1;
    // Now there is room again.
    fs::set_permissions(&place, fs::Permissions::from_mode(0o700)).unwrap();
    daemon.ask(&["wait", &job]);
    assert!(
        taken <= 4_000_000,
        "{taken} bytes with 2 MB allowed, {state}"
    );
}

/// As on a full disk after a restart, when nothing can be added to the ledger
/// and the room that was set aside has been used already.
#[test]
fn if_the_ledger_takes_nothing_at_the_start_whoever_asks_hears_why() {
    use std::os::unix::fs::PermissionsExt;
    let mut daemon = Daemon::new("noroom");
    let job = daemon.submit(&[], &["/usr/bin/true"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    daemon.crash();
    let ledger = daemon.folder.join("home/ledger.db");
    fs::set_permissions(&ledger, fs::Permissions::from_mode(0o400)).unwrap();
    daemon.launch();
    let begun = std::time::Instant::now();
    let mut ended = None;
    let mut said = String::new();
    while begun.elapsed().as_secs() < 5 && ended.is_none() {
        let answer = daemon.run(&["status", &job]);
        said = String::from_utf8_lossy(&answer.stderr).into_owned();
        ended = daemon.process.as_mut().unwrap().try_wait().unwrap();
    }
    if ended.is_some() {
        said = String::from_utf8_lossy(&daemon.run(&["status", &job]).stderr).into_owned();
        daemon.process = None;
    }
    assert!(
        ended.is_none() && said.contains("ledger"),
        "it has ended with {ended:?}, and whoever asks hears only: {said}"
    );
}

/// Whoever starts next can only stop what is on the list.
#[test]
fn a_list_of_processes_that_could_not_be_stored_is_stored_once_there_is_room() {
    use std::os::unix::fs::PermissionsExt;
    for blocked in [false, true] {
        let daemon = Daemon::new("list");
        let go = daemon.folder.join("go");
        let sleeper = format!("sleep {}", odd("20.25"));
        let script = format!(
            "while [ ! -e {} ]; do sleep 0.2; done; {sleeper} & wait",
            go.display()
        );
        let job = daemon.submit(&[], &["/bin/sh", "-c", &script]);
        until("it runs", || {
            daemon.read(&job, "procs.json").contains("\"known\"")
        });
        let folder = daemon.folder.join("home/jobs").join(&job);
        let allow = |mode| fs::set_permissions(&folder, fs::Permissions::from_mode(mode)).unwrap();
        // Nothing new fits into its folder, as on a full disk.
        allow(if blocked { 0o500 } else { 0o700 });
        fs::write(&go, "").unwrap();
        until("the child is there", || {
            common::shown(&sleeper)
                .iter()
                .any(|l| !l.contains("/bin/sh"))
        });
        std::thread::sleep(std::time::Duration::from_millis(3_000));
        allow(0o700);
        let line = common::shown(&sleeper);
        let line = line.iter().find(|l| !l.contains("/bin/sh")).unwrap();
        let pid = line.split_whitespace().next().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5_000));
        let list = daemon.read(&job, "procs.json");
        let (_, status) = daemon.ask(&["status", &job]);
        daemon.ask(&["cancel", &job]);
        daemon.ask(&["wait", &job]);
        assert!(
            list.contains(&format!("\"pid\":{pid},")),
            "blocked: {blocked}, process {pid} is not on the list: {list}\n{status}"
        );
    }
}

/// Start it and see for some seconds whether it stays. Says what it has logged
/// if not.
fn stays(daemon: &mut Daemon) -> Result<(), String> {
    daemon.launch();
    let begun = std::time::Instant::now();
    while begun.elapsed().as_secs() < 5 {
        if let Some(code) = daemon.process.as_mut().unwrap().try_wait().unwrap() {
            daemon.process = None;
            let own = fs::read_to_string(daemon.folder.join("home/logs/scheduler.log")).unwrap();
            return Err(format!("it ends with {code}: {own}"));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Ok(())
}

/// The ledger is healthy. Only the folder of an old job cannot be opened.
#[test]
fn one_folder_that_cannot_be_read_does_not_keep_the_scheduler_from_starting() {
    use std::os::unix::fs::PermissionsExt;
    let mut daemon = Daemon::new("shut");
    let old = daemon.submit(&[], &["/usr/bin/true"]);
    let other = daemon.submit(&[], &["/usr/bin/true"]);
    assert_eq!(daemon.ask(&["wait", &old]).0, 0);
    assert_eq!(daemon.ask(&["wait", &other]).0, 0);
    daemon.crash();
    let place = daemon.folder.join("home/jobs").join(&old);
    let allow = |mode| fs::set_permissions(&place, fs::Permissions::from_mode(mode)).unwrap();
    allow(0o000);
    // As launchd does it.
    let first = stays(&mut daemon);
    let second = if first.is_err() {
        stays(&mut daemon)
    } else {
        Ok(())
    };
    allow(0o700);
    assert!(first.is_ok() || second.is_ok(), "{first:?}\n{second:?}");
}

/// Somebody has put a copy of the folder from yesterday back in its place, as
/// a backup does it: what was there then is as it was then, and what has come
/// since stays.
#[test]
fn after_a_backup_was_put_back_jobs_are_still_accepted() {
    let mut daemon = Daemon::new("backup");
    let home = daemon.folder.join("home");
    let first = daemon.submit(&[], &["/usr/bin/true"]);
    assert_eq!(daemon.ask(&["wait", &first]).0, 0);
    daemon.crash();
    let ours = ["ledger.db", "ledger.db-wal", "ledger.db-shm", "ledger.mark"];
    let backup = daemon.folder.join("backup");
    fs::create_dir(&backup).unwrap();
    for name in ours {
        fs::copy(home.join(name), backup.join(name)).unwrap();
    }
    daemon.start();
    let since = daemon.submit(&[], &["/bin/sh", "-c", "exit 7"]);
    assert_eq!(daemon.ask(&["wait", &since]).0, 7);
    daemon.crash();
    for name in ours {
        fs::copy(backup.join(name), home.join(name)).unwrap();
    }
    daemon.start();
    let submit = |request: &str| {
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
    };
    let (_, known) = daemon.ask(&["status", &since]);
    let answers = [submit("one"), submit("two")];
    assert!(
        answers.iter().all(|(code, _)| *code == 0),
        "job {since} is now {known}; new ones: {answers:#?}, alarms: {:?}",
        alarms(&daemon)
    );
}

/// The queue was removed with `--keep-logs`, somebody has looked at what was
/// kept with the Finder, and then it was installed again.
#[test]
fn a_new_queue_next_to_output_that_was_looked_at_starts_jobs() {
    // Without that it works.
    begin_next_to_kept_output(false);
    begin_next_to_kept_output(true);
}

fn begin_next_to_kept_output(looked_at: bool) {
    let mut daemon = Daemon::new("kept");
    let home = daemon.folder.join("home");
    let job = daemon.submit(&[], &["/bin/sh", "-c", "echo precious"]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    daemon.crash();
    // What `uninstall --keep-logs` leaves: the sign, the output, our own log.
    for item in fs::read_dir(&home).unwrap() {
        let path = item.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !["jobs", "logs", ".smartqueue"].contains(&&*name) {
            fs::remove_file(path).unwrap();
        }
    }
    for item in fs::read_dir(home.join("jobs").join(&job)).unwrap() {
        let path = item.unwrap().path();
        if path.extension().is_none_or(|e| e != "log") {
            fs::remove_file(path).unwrap();
        }
    }
    if looked_at {
        fs::write(home.join("jobs").join(&job).join(".DS_Store"), "x").unwrap();
    }
    // The settings of these tests, prepared before the first start.
    fs::write(home.join("config.toml"), common::CONFIG).unwrap();
    daemon.start();
    let new = daemon.submit(&[], &["/usr/bin/true"]);
    let (code, answer) = daemon.ask(&["wait", &new, "--timeout", "10"]);
    let (_, old) = daemon.ask(&["status", &job]);
    assert_eq!(
        code,
        0,
        "looked at: {looked_at}, {answer}\nalarms: {:?}\nthe job from before: {old}",
        alarms(&daemon)
    );
}
