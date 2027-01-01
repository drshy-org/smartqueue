//! A newer version has written the ledger, and then somebody has put this one
//! back, while one job runs and another one waits.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use common::{Daemon, until};
use rusqlite::Connection;
use serde_json::Value;

/// Adds a line every half second until the file `go` is there, but not for ever.
const RUNS: &str = "echo begin >> ran; i=0; while [ ! -e go ] && [ $i -lt 160 ]; do \
     i=$((i+1)); echo beat >> beats; sleep 0.5; done; echo end >> ran; exit 5";

/// Everything that is kept, except for what the scheduler itself has to say and
/// what belongs to its process.
fn kept(daemon: &Daemon) -> BTreeMap<String, Vec<u8>> {
    let items = fs::read_dir(daemon.folder.join("home")).unwrap();
    let files = items
        .map(|item| item.unwrap().path())
        .filter(|p| p.is_file());
    let named = files.map(|p| (p.file_name().unwrap().to_str().unwrap().to_owned(), p));
    named
        .filter(|(name, _)| !["scheduler.lock", "spare", "spare.tmp"].contains(&&**name))
        .map(|(name, path)| (name, fs::read(path).unwrap()))
        .collect()
}

fn lines(path: &Path) -> usize {
    fs::read_to_string(path).unwrap_or_default().lines().count()
}

/// Change the ledger while no scheduler runs, and put everything into one file.
fn change(daemon: &Daemon, sql: &str) {
    let db = Connection::open(daemon.folder.join("home/ledger.db")).unwrap();
    db.execute_batch(sql).unwrap();
    drop(db);
    assert!(!daemon.folder.join("home/ledger.db-wal").exists());
}

/// `newer`: what the newer version has done to the ledger. `older`: undo it.
fn put_this_version_back(newer: &str, older: &str) {
    let mut daemon = Daemon::new("back");
    let settings = format!("{}gpu_slots = 1\n", common::CONFIG);
    fs::write(daemon.folder.join("home/config.toml"), settings).unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    let ended = daemon.submit(&[], &["/bin/sh", "-c", "exit 3"]);
    assert_eq!(daemon.ask(&["wait", &ended]).0, 3);
    let runs = daemon.submit(&["--gpu", "yes"], &["/bin/sh", "-c", RUNS]);
    until("it runs", || daemon.state(&runs) == "running");
    // Only one GPU job may run at a time.
    let waits = daemon.submit(&["--gpu", "yes"], &["/bin/sh", "-c", "echo x >> waited"]);
    assert_eq!(daemon.state(&waits), "queued");
    daemon.crash();
    change(&daemon, newer);
    let before = kept(&daemon);

    daemon.launch();
    until("it says why", || {
        daemon.ask(&["machine"]).1["code"] == "daemon_too_old"
    });
    let begun = Instant::now();
    let everybody: [&[&str]; 12] = [
        &["status", &runs],
        &["status", &waits],
        &["status", &ended],
        &["list"],
        &["machine"],
        &["wait", &ended],
        &["logs", &runs],
        &["cancel", &waits],
        &["retry", &ended],
        &["level", &waits, "urgent"],
        &["reload"],
        &["gpu-resume"],
    ];
    let is_told = |answer: &Value| {
        let text = answer["message"].as_str().unwrap_or_default();
        answer["code"] == "daemon_too_old" && text.contains("newer than this program")
    };
    for ask in everybody {
        let (code, answer) = daemon.ask(ask);
        assert!(code != 0 && is_told(&answer), "{ask:?}: {code}, {answer}");
    }
    let submit = [
        "submit",
        "--mem",
        "0.01",
        "--gpu",
        "no",
        "--can-stop",
        "yes",
        "--",
        "/usr/bin/touch",
        "new",
    ];
    let (code, answer) = daemon.ask(&submit);
    assert!(code != 0 && is_told(&answer), "{code}, {answer}");
    // Whoever does not ask for JSON is told as well.
    let said = daemon.run(&["status"]);
    let said = String::from_utf8_lossy(&said.stderr).into_owned();
    assert!(said.contains("newer than this program"), "{said}");

    // Long enough for whatever is done every few seconds.
    let beats = daemon.folder.join("beats");
    let so_far = lines(&beats);
    std::thread::sleep(Duration::from_secs(7).saturating_sub(begun.elapsed()));
    until("the running job goes on", || lines(&beats) > so_far + 2);
    // It also ends without anybody to look after it.
    fs::write(daemon.folder.join("go"), "").unwrap();
    until("its result is stored", || {
        daemon.file(&runs, "attempt-1.result.json").exists()
    });
    std::thread::sleep(Duration::from_secs(1));
    assert!(!daemon.folder.join("waited").exists(), "it was started");
    assert!(!daemon.folder.join("new").exists(), "it was accepted");
    assert!(
        daemon
            .process
            .as_mut()
            .unwrap()
            .try_wait()
            .unwrap()
            .is_none()
    );
    let after = kept(&daemon);
    let names = |all: &BTreeMap<String, Vec<u8>>| all.keys().cloned().collect::<Vec<_>>();
    let changed: Vec<_> = before
        .keys()
        .filter(|&n| after.get(n) != before.get(n))
        .collect();
    assert!(
        changed.is_empty() && names(&before).iter().all(|n| after.contains_key(n)),
        "changed: {changed:?}, before {:?}, after {:?}",
        names(&before),
        names(&after)
    );
    let broken: Vec<_> = names(&after)
        .into_iter()
        .filter(|n| n.contains("broken"))
        .collect();
    assert!(broken.is_empty(), "{broken:?}");

    // The newer version is put back. It finds everything as it was.
    daemon.crash();
    change(&daemon, older);
    daemon.start();
    let (code, answer) = daemon.ask(&["wait", &runs]);
    assert_eq!((code, &answer["attempt"]), (5, &1.into()), "{answer}");
    assert_eq!(daemon.ask(&["wait", &waits]).0, 0);
    assert_eq!(daemon.ask(&["wait", &ended]).0, 3);
    let read = |name: &str| fs::read_to_string(daemon.folder.join(name)).unwrap();
    assert_eq!(
        (read("ran"), read("waited")),
        ("begin\nend\n".into(), "x\n".into())
    );
    let (_, machine) = daemon.ask(&["machine"]);
    assert_eq!(machine["alarms"], serde_json::json!([]), "nothing was lost");
    let next: i64 = daemon.submit(&[], &["/usr/bin/true"]).parse().unwrap();
    assert_eq!(next, waits.parse::<i64>().unwrap() + 1);
}

#[test]
fn a_ledger_with_a_higher_number_is_left_alone_while_jobs_run_and_wait() {
    put_this_version_back("UPDATE meta SET schema = 2", "UPDATE meta SET schema = 1");
}

/// A new number means that something in it has changed. What this version does
/// not find must not be added.
#[test]
fn nothing_is_added_to_a_ledger_that_is_built_differently() {
    put_this_version_back(
        "ALTER TABLE meta RENAME COLUMN writes TO changes; UPDATE meta SET schema = 2",
        "ALTER TABLE meta RENAME COLUMN changes TO writes; UPDATE meta SET schema = 1",
    );
}

/// Nor must it be taken for damage. Then whoever waits would be interrupted.
#[test]
fn a_ledger_that_is_built_differently_is_not_put_together_again() {
    put_this_version_back(
        "ALTER TABLE meta RENAME COLUMN ledger_id TO name; UPDATE meta SET schema = 2",
        "ALTER TABLE meta RENAME COLUMN name TO ledger_id; UPDATE meta SET schema = 1",
    );
}
