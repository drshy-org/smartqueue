//! Jobs from some folders count one level higher or lower. That decides who
//! starts first and who is stopped last, for jobs that all say `normal`.

mod common;

use std::fs;
use std::time::SystemTime;

use common::{CONFIG, Daemon, until};
use serde_json::{Value, json};

#[test]
#[ignore = "this is the scheduler of the other tests"]
fn scheduler() {
    common::pretended::serve();
}

/// Other programs use so much that none of the jobs here fits.
const CROWDED_MB: u64 = 50_000;
const USUAL_MB: u64 = 8_192;

/// From then on these folders count as something else.
fn levels(daemon: &Daemon, folders: &[(&str, &str)]) {
    let mut config = format!("{CONFIG}[folder_level]\n");
    for (folder, shift) in folders {
        let folder = daemon.folder.join(folder);
        config += &format!("\"{}\" = \"{shift}\"\n", folder.display());
    }
    fs::write(daemon.folder.join("home/config.toml"), config).unwrap();
    let (code, answer) = daemon.ask(&["reload"]);
    assert_eq!((code, &answer["hints"]), (0, &Value::Null), "{answer}");
}

fn folders(daemon: &Daemon, names: &[&str]) {
    for name in names {
        fs::create_dir_all(daemon.folder.join(name)).unwrap();
    }
}

/// Two of these do not fit at the same time. Each says when its turn was.
fn big(daemon: &Daemon, folder: &str, by: &str, name: &str) -> String {
    let order = daemon.folder.join("order");
    let script = format!("echo {name} >> '{}'", order.display());
    daemon.submit(
        &["--cwd", folder, "--by", by, "--mem", "30 GB"],
        &["/bin/sh", "-c", &script],
    )
}

/// The jobs have their turn one after the other: who was when?
fn turns(daemon: &Daemon, jobs: &[String]) -> Vec<String> {
    let order = || fs::read_to_string(daemon.folder.join("order")).unwrap_or_default();
    assert_eq!(order(), "", "somebody has not waited");
    daemon.claim(USUAL_MB, 1);
    for job in jobs {
        assert_eq!(daemon.ask(&["wait", job]).0, 0);
    }
    order().lines().map(str::to_owned).collect()
}

/// The level that counts, and the one it was submitted with.
fn level(daemon: &Daemon, job: &str) -> (Value, Value) {
    let (_, answer) = daemon.ask(&["status", job]);
    (answer["level"].clone(), answer["submitted_level"].clone())
}

fn both(counts: &str, submitted: &str) -> (Value, Value) {
    (json!(counts), json!(submitted))
}

#[test]
fn whoever_works_in_a_raised_folder_goes_first() {
    let daemon = Daemon::pretended("first");
    folders(&daemon, &["site/deep", "site-old", "sit", "other"]);
    levels(&daemon, &[("site", "raise")]);
    daemon.claim(CROWDED_MB, 1);
    let jobs = [
        big(&daemon, "site-old", "a", "old"),
        big(&daemon, "other", "b", "other"),
        big(&daemon, "sit", "e", "shorter"),
        big(&daemon, "site-old", "a", "old-again"),
        big(&daemon, "site", "c", "site"),
        big(&daemon, "site/deep", "d", "deep"),
        big(&daemon, "site", "c", "site-again"),
    ];
    let raised = [false, false, false, false, true, true, true];
    for (job, raised) in jobs.iter().zip(raised) {
        let counts = if raised { "high" } else { "normal" };
        assert_eq!(level(&daemon, job), both(counts, "normal"), "job {job}");
    }
    // Among equals the submitters take turns, as always.
    assert_eq!(
        turns(&daemon, &jobs),
        [
            "site",
            "deep",
            "site-again",
            "old",
            "other",
            "shorter",
            "old-again"
        ]
    );
}

/// Among equals the last one to start is the first to be stopped.
#[test]
fn whoever_works_in_a_raised_folder_is_stopped_last() {
    let daemon = Daemon::pretended("last");
    folders(&daemon, &["site/deep", "site-old", "other"]);
    levels(&daemon, &[("site", "raise")]);
    let runs = |folder: &str, by: &str| {
        let options = ["--cwd", folder, "--by", by, "--mem", "8 GB"];
        let job = daemon.submit(&options, &["/bin/sleep", "300"]);
        until("it runs", || daemon.state(&job) == "running");
        job
    };
    let site = runs("site", "a");
    let old = runs("site-old", "b");
    let other = runs("other", "c");
    let deep = runs("site/deep", "d");
    let names = [
        (&site, "site"),
        (&old, "old"),
        (&other, "other"),
        (&deep, "deep"),
    ];

    daemon.claim(62_000, 4);
    let stop = |job: &str| daemon.file(job, "attempt-1.stop.json");
    until("all have been told to stop", || {
        names.iter().all(|(job, _)| stop(job).exists())
    });
    let told = |job: &str| -> SystemTime { stop(job).metadata().unwrap().modified().unwrap() };
    let mut order = names;
    order.sort_by_key(|(job, _)| told(job));
    let order = order.map(|(_, name)| name);
    for (job, _) in names {
        daemon.ask(&["cancel", job]);
        assert_eq!(daemon.ask(&["wait", job]).0, 120);
    }
    assert_eq!(order, ["other", "old", "deep", "site"]);
}

#[test]
fn those_that_wait_follow_a_change_of_the_settings() {
    let daemon = Daemon::pretended("change");
    folders(&daemon, &["one", "two", "three", "four"]);
    levels(&daemon, &[("one", "raise")]);
    daemon.claim(CROWDED_MB, 1);
    let jobs = ["one", "two", "three", "four"].map(|name| big(&daemon, name, name, name));
    let now = || jobs.each_ref().map(|job| level(&daemon, job).0);
    assert_eq!(now(), ["high", "normal", "normal", "normal"]);
    levels(&daemon, &[("one", "lower"), ("three", "raise")]);
    assert_eq!(now(), ["low", "normal", "high", "normal"]);
    assert_eq!(turns(&daemon, &jobs), ["three", "two", "four", "one"]);
}

/// Whoever has not heard the answer sends the same thing once more, and cannot
/// know that somebody has changed the settings meanwhile.
#[test]
fn a_request_stays_the_same_when_its_folder_counts_more_than_before() {
    let daemon = Daemon::pretended("same");
    folders(&daemon, &["site"]);
    daemon.claim(CROWDED_MB, 1);
    let send = |level: &str| {
        let mut args = vec!["submit", "--mem", "30 GB", "--gpu", "no"];
        args.extend(["--can-stop", "yes", "--request-id", "nightly"]);
        args.extend(["--cwd", "site", "--level", level, "--", "/usr/bin/true"]);
        daemon.ask(&args)
    };
    let (code, answer) = send("normal");
    assert_eq!((code, &answer["job"]), (0, &json!(1)), "{answer}");
    for (shift, counts) in [("raise", "high"), ("lower", "low")] {
        levels(&daemon, &[("site", shift)]);
        let (code, answer) = send("normal");
        assert_eq!((code, &answer["job"]), (0, &json!(1)), "{shift}: {answer}");
        assert_eq!(level(&daemon, "1"), both(counts, "normal"));
        // That is what counts now, but not what was asked for.
        let (code, answer) = send(counts);
        assert_ne!(code, 0, "{shift}: {answer}");
        assert_eq!(answer["code"], "request_id_conflict", "{shift}: {answer}");
    }
    daemon.ask(&["level", "1", "urgent"]);
    let (code, answer) = send("normal");
    assert_eq!((code, &answer["job"]), (0, &json!(1)), "by hand: {answer}");

    daemon.claim(USUAL_MB, 1);
    assert_eq!(daemon.ask(&["wait", "1"]).0, 0);
    let (code, answer) = send("normal");
    assert_eq!((code, &answer["job"]), (0, &json!(1)), "ended: {answer}");
    assert_eq!(answer["attempt"], 1, "it has not run again: {answer}");
}

#[test]
fn a_level_set_by_hand_no_longer_follows_the_folder() {
    let mut daemon = Daemon::pretended("hand");
    folders(&daemon, &["site", "other"]);
    levels(&daemon, &[("site", "raise")]);
    daemon.claim(CROWDED_MB, 1);
    let by_hand = big(&daemon, "site", "a", "by-hand");
    let follows = big(&daemon, "site", "b", "follows");
    let other = big(&daemon, "other", "c", "other");
    assert_eq!(daemon.ask(&["level", &by_hand, "low"]).0, 0);
    let now = |daemon: &Daemon| [&by_hand, &follows].map(|job| level(daemon, job).0);
    assert_eq!(now(&daemon), ["low", "high"]);
    levels(&daemon, &[("site", "lower")]);
    assert_eq!(now(&daemon), ["low", "low"]);
    // Set to what the folder makes of it anyway: that stays as well.
    assert_eq!(daemon.ask(&["level", &by_hand, "normal"]).0, 0);
    levels(&daemon, &[("site", "raise")]);
    assert_eq!(now(&daemon), ["normal", "high"]);
    daemon.crash();
    daemon.start();
    assert_eq!(now(&daemon), ["normal", "high"], "after a crash");
    assert_eq!(daemon.ask(&["level", &by_hand, "low"]).0, 0);
    let jobs = [by_hand, follows, other];
    assert_eq!(turns(&daemon, &jobs), ["follows", "other", "by-hand"]);
}
