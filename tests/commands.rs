//! What the commands answer, and that the settings have an effect.

mod common;

use std::fs;
use std::process::Command;

use common::{Daemon, until};
use serde_json::{Value, json};

fn number(value: &Value) -> f64 {
    value.as_f64().unwrap_or_else(|| panic!("{value}"))
}

const NAP: &[&str] = &["/bin/sleep", "600"];

#[test]
#[ignore = "this is the scheduler of other tests"]
fn scheduler() {
    common::pretended::serve();
}

#[test]
fn a_job_waits_if_the_memory_is_not_there() {
    // With the numbers of this very machine. Nothing is really used. As much
    // as that never becomes free just because somebody closes a program.
    let daemon = Daemon::new("room");
    let (_, machine) = daemon.ask(&["machine"]);
    let most = number(&machine["total_gb"]) - number(&machine["reserve_gb"]);
    let room = number(&machine["available_gb"]) - number(&machine["reserve_gb"]);
    let much = format!("{}", most - 0.1);
    assert!(most - room > 1.0, "all of the memory is free: {machine}");
    let (code, answer) = daemon.ask(&[
        "submit",
        "--mem",
        &much,
        "--gpu",
        "no",
        "--can-stop",
        "yes",
        "--",
        "/usr/bin/true",
    ]);
    assert_eq!((code, &answer["state"]), (0, &json!("queued")), "{answer}");
    assert_eq!(answer["ahead"], 0, "{answer}");
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.contains("of memory are missing"), "{reason}");
    assert!(number(&answer["short_by_gb"]) > 0.5, "{answer}");
    std::thread::sleep(std::time::Duration::from_secs(3));
    let (_, answer) = daemon.ask(&["status", "1"]);
    assert_eq!(answer["state"], "queued", "{answer}");
    // Somebody has the memory, and has a name.
    let outside = answer["outside"].as_array().unwrap();
    assert!((1..=3).contains(&outside.len()), "{answer}");
    assert!(number(&outside[0]["mb"]) > 100.0, "{answer}");

    // A small one behind it starts all the same.
    let small = daemon.submit(&[], &["/usr/bin/true"]);
    assert_eq!(daemon.ask(&["wait", &small]).0, 0);
    let (_, list) = daemon.ask(&["list"]);
    assert_eq!(list["totals"], json!({"queued": 1, "succeeded": 1}));
    assert_eq!(list["longest_waiting"]["job"], 1, "{list}");
    assert_eq!(daemon.ask(&["cancel", "1"]).1["state"], "cancelled");
    assert_eq!(daemon.ask(&["wait", "1"]).0, 120);

    let too_much = format!("{}", most + 1.0);
    let (code, answer) = daemon.ask(&[
        "submit",
        "--mem",
        &too_much,
        "--gpu",
        "no",
        "--can-stop",
        "yes",
        "--",
        "/usr/bin/true",
    ]);
    assert_eq!(
        (code, &answer["code"]),
        (1, &json!("too_large")),
        "{answer}"
    );
}

#[test]
fn a_job_over_its_own_limit_is_stopped_and_not_run_again() {
    let daemon = Daemon::new("limit");
    let script = "import time; print('begins', flush=True); time.sleep(2); \
                  x = b'x' * 120_000_000; time.sleep(600)";
    let job = daemon.submit(
        &["--mem", "50 MB", "--stop-above", "80 MB"],
        &["/usr/bin/python3", "-c", script],
    );
    let (code, answer) = daemon.ask(&["wait", &job]);
    assert_eq!(
        (code, &answer["state"]),
        (121, &json!("gave_up")),
        "{answer}"
    );
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.contains("80 MB"), "{reason}");
    // It is stopped as soon as it is over, perhaps before it has all it wants.
    let peak_mb = number(&answer["peak_gb"]) * 1024.0;
    assert!(peak_mb > 80.0, "{answer}");
    assert_eq!(answer["last_lines"], json!(["begins"]), "{answer}");
    assert_eq!(answer["attempt"], 1);

    // The same limit again, or a higher one, but not one below what it needs.
    let too_little = format!("{} MB", peak_mb - 2.0);
    let (_, refused) = daemon.ask(&["retry", &job, "--mem", &too_little]);
    assert_eq!(refused["code"], "bad_value", "{refused}");
    let wish = [
        "retry",
        &job,
        "--mem",
        "200 MB",
        "--stop-above",
        "300 MB",
        "--seen",
        "1",
    ];
    daemon.ask(&wish);
    until("it runs again", || daemon.state(&job) == "running");
    let (_, again) = daemon.ask(&wish);
    assert_eq!(
        (&again["attempt"], &again["state"]),
        (&json!(2), &json!("running"))
    );
    daemon.ask(&["cancel", &job]);
    assert_eq!(daemon.ask(&["wait", &job]).0, 120);
}

#[test]
fn whoever_runs_too_long_is_mentioned_everywhere() {
    let daemon = Daemon::new("long");
    let job = daemon.submit(&["--remind-after", "1s"], NAP);
    until("there is a reminder", || {
        daemon.ask(&["status", &job]).1["alarms"][0]["kind"] == "remind"
    });
    let (_, list) = daemon.ask(&["list"]);
    assert_eq!(list["alarms"][0]["job"], 1, "{list}");
    let text = String::from_utf8(daemon.run(&["status"]).stdout).unwrap();
    assert!(
        text.contains("warning: it has been running for longer"),
        "{text}"
    );
    daemon.ask(&["cancel", &job]);
    daemon.ask(&["wait", &job]);
    assert_eq!(daemon.ask(&["machine"]).1["alarms"], json!([]));
}

#[test]
fn settings_count_after_a_reload_and_survive_a_restart() {
    let mut daemon = Daemon::new("settings");
    let file = daemon.folder.join("home/config.toml");
    let before = fs::read_to_string(&file).unwrap();
    let reserve = |daemon: &Daemon| number(&daemon.ask(&["machine"]).1["reserve_gb"]);
    let usual = reserve(&daemon);
    // In parts of the memory, so that it fits every Mac.
    let quarter = number(&daemon.ask(&["machine"]).1["total_gb"]) / 4.0;

    fs::write(
        &file,
        format!("{before}reserve = \"25%\"\norder = [\"turns\"]\n"),
    )
    .unwrap();
    let (_, machine) = daemon.ask(&["machine"]);
    assert_eq!(machine["config"]["changed"], true, "{machine}");
    assert!((reserve(&daemon) - usual).abs() < 0.01);
    daemon.crash();
    daemon.start();
    assert!(
        (reserve(&daemon) - usual).abs() < 0.01,
        "nobody said reload"
    );
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    assert!((reserve(&daemon) - quarter).abs() < 0.01);

    // Everything or nothing.
    fs::write(&file, format!("{before}reserve = \"30%\"\ngpu_slots = 0\n")).unwrap();
    let (code, answer) = daemon.ask(&["reload"]);
    assert_eq!(
        (code, &answer["code"]),
        (1, &json!("bad_config")),
        "{answer}"
    );
    let message = answer["message"].as_str().unwrap();
    assert!(message.contains("line 4"), "{message}");
    daemon.crash();
    daemon.start();
    let (_, machine) = daemon.ask(&["machine"]);
    assert!((number(&machine["reserve_gb"]) - quarter).abs() < 0.01);
    assert_eq!(
        machine["config"],
        json!({"order": ["turns"], "changed": true})
    );

    // A level says nothing if nobody asks for it.
    let (_, answer) = daemon.ask(&[
        "submit",
        "--mem",
        "0.01",
        "--gpu",
        "no",
        "--can-stop",
        "yes",
        "--level",
        "high",
        "--",
        "/usr/bin/true",
    ]);
    assert!(
        answer["notes"][0].as_str().unwrap().contains("level"),
        "{answer}"
    );
}

/// The scheduler itself says what counts. Without one, the files say it.
#[test]
fn every_setting_is_shown_with_where_it_comes_from() {
    let mut daemon = Daemon::new("shown");
    let file = daemon.folder.join("home/config.toml");
    let setting = |all: &Value, name: &str| {
        let all = all["settings"].as_array().unwrap();
        let found = all.iter().find(|one| one["name"] == name);
        found.unwrap_or_else(|| panic!("{name}: {all:?}")).clone()
    };
    let show = |daemon: &Daemon, who: &str, changed: bool| {
        let (code, all) = daemon.ask(&["settings"]);
        assert_eq!(code, 0, "{all}");
        assert_eq!(all["answered_by"], who, "{all}");
        assert_eq!(all["changed"], changed, "{all}");
        assert_eq!(all["file"].as_str(), file.to_str());
        all
    };
    // Before that no GPU job may start, and the command says so.
    let gpu_is_known = |daemon: &Daemon| {
        until("macOS to say what the GPU may use", || {
            daemon.ask(&["machine"]).1["gpu"]["slots"] != 0
        });
    };
    gpu_is_known(&daemon);
    let all = show(&daemon, "scheduler", false);
    assert!(all.get("notes").is_none(), "{all}");
    assert_eq!(
        setting(&all, "calm_before_rerun"),
        json!({"name": "calm_before_rerun", "value": "5s", "from": "file", "default": "30s"})
    );
    assert_eq!(setting(&all, "log_max")["from"], "default");
    let slots = setting(&all, "gpu_slots");
    assert_eq!(
        (&slots["value"], &slots["from"]),
        (&json!("auto"), &json!("default"))
    );
    assert!(slots["now"].is_u64(), "{slots}");

    // What is in the file counts only after a `reload`, and an explanation never.
    let before = fs::read_to_string(&file).unwrap();
    let text = "#log_max = \"100 MB\"\nlog_keep = \"24h\"\ngpu_slots = 3\nshares.license = 2\n";
    fs::write(&file, format!("{before}{text}")).unwrap();
    let all = show(&daemon, "scheduler", true);
    assert_eq!(setting(&all, "gpu_slots"), slots);
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    let check = |all: &Value| {
        assert_eq!(setting(all, "gpu_slots")["value"], 3);
        assert_eq!(setting(all, "gpu_slots")["from"], "file");
        assert_eq!(setting(all, "log_keep")["from"], "file");
        assert_eq!(setting(all, "log_max")["value"], "50 MB");
        assert_eq!(setting(all, "log_max")["from"], "default");
        let license = json!({"name": "shares.license", "value": 2, "from": "file"});
        assert_eq!(setting(all, "shares.license"), license);
    };
    check(&show(&daemon, "scheduler", false));
    let output = daemon.run(&["settings"]);
    let text = String::from_utf8(output.stdout).unwrap();
    let line = text.lines().find(|line| line.starts_with("gpu_slots "));
    let words: Vec<_> = line.unwrap().split_whitespace().collect();
    assert_eq!(
        words,
        [
            "gpu_slots",
            "3",
            "from",
            "the",
            "file,",
            "default",
            "\"auto\""
        ]
    );

    daemon.crash();
    let all = show(&daemon, "files", false);
    let note = all["notes"][0].as_str().unwrap();
    assert!(note.contains("the scheduler could not be asked"), "{note}");
    check(&all);
    daemon.start();
    check(&show(&daemon, "scheduler", false));
}

/// Two builds of the same number would be hard to tell apart otherwise.
#[test]
fn everybody_names_the_same_version() {
    let daemon = Daemon::new("version");
    let version = env!("CARGO_PKG_VERSION");
    let output = daemon.run(&["--version"]).stdout;
    let said = String::from_utf8(output).unwrap();
    assert_eq!(said.trim().split(' ').next_back(), Some(version), "{said}");
    assert_eq!(daemon.ask(&["machine"]).1["version"], version);
    assert_eq!(daemon.ask(&["settings"]).1["version"], version);
    assert!(daemon.story().contains(version), "{}", daemon.story());
}

#[test]
fn without_its_settings_nothing_starts() {
    let mut daemon = Daemon::new("lost");
    let running = daemon.submit(&[], NAP);
    until("it runs", || daemon.state(&running) == "running");
    daemon.crash();
    fs::remove_file(daemon.folder.join("home/config.applied.toml")).unwrap();
    daemon.start();
    let job = daemon.submit(&[], &["/usr/bin/true"]);
    std::thread::sleep(std::time::Duration::from_secs(2));
    let (_, answer) = daemon.ask(&["status", &job]);
    assert_eq!(answer["state"], "queued", "{answer}");
    let (_, machine) = daemon.ask(&["machine"]);
    assert_eq!(machine["alarms"][0]["kind"], "config", "{machine}");
    assert!(machine["closed"].as_str().is_some(), "{machine}");
    assert_eq!(daemon.state(&running), "running");
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    assert_eq!(daemon.ask(&["machine"]).1["alarms"], json!([]));
    daemon.ask(&["cancel", &running]);
    assert_eq!(daemon.ask(&["wait", &running]).0, 120);
}

#[test]
fn one_gpu_job_after_the_other_if_the_settings_say_so() {
    let daemon = Daemon::new("gpu");
    let file = daemon.folder.join("home/config.toml");
    fs::write(&file, format!("{}gpu_slots = 1\n", common::CONFIG)).unwrap();
    daemon.ask(&["reload"]);
    let gpu = |level| {
        let options = ["--gpu", "yes", "--level", level];
        daemon.submit(&options, &["/bin/sh", "-c", "date +%s >> ran; sleep 1"])
    };
    let (first, second, third) = (gpu("normal"), gpu("low"), gpu("normal"));
    until("the first runs", || daemon.state(&first) == "running");
    let (_, answer) = daemon.ask(&["status", &third]);
    assert_eq!(
        (&answer["state"], &answer["ahead"]),
        (&json!("queued"), &json!(0))
    );
    let reason = answer["reason"].as_str().unwrap();
    assert!(reason.contains("one job may be on the GPU"), "{reason}");
    // The last one is in a hurry after all.
    let (_, answer) = daemon.ask(&["level", &second, "urgent"]);
    assert_eq!(
        (&answer["level"], &answer["ahead"]),
        (&json!("urgent"), &json!(0))
    );
    assert_eq!(daemon.ask(&["wait", &second]).0, 0);
    assert_ne!(daemon.state(&third), "succeeded");
    assert_eq!(daemon.ask(&["wait", &third]).0, 0);
    let (code, answer) = daemon.ask(&["level", &third, "low"]);
    assert_eq!((code, &answer["code"]), (1, &json!("already_finished")));
    let ran = fs::read_to_string(daemon.folder.join("ran")).unwrap();
    let times: Vec<i64> = ran.lines().map(|l| l.parse().unwrap()).collect();
    assert_eq!(times.len(), 3);
    assert!(times.windows(2).all(|t| t[1] > t[0]), "{times:?}");
    let (_, answer) = daemon.ask(&["gpu-resume"]);
    assert!(
        answer["message"]
            .as_str()
            .unwrap()
            .contains("nothing to do")
    );
}

#[test]
fn jobs_run_at_the_same_time_as_long_as_their_shares_fit() {
    let daemon = Daemon::new("shares");
    let file = daemon.folder.join("home/config.toml");
    let text = format!("{}[shares]\nlicense = 2\n", common::CONFIG);
    fs::write(&file, text).unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    let sleep = ["/bin/sleep", &common::odd("60.")];
    let half = daemon.submit(&["--gpu", "yes"], &sleep);
    let small = daemon.submit(&["--share", "gpu=30", "--share", "license=2"], &sleep);
    for job in [&half, &small] {
        until("it runs", || daemon.state(job) == "running");
    }
    let waits = daemon.submit(&["--share", "license=1", "--share", "gpu=21"], &sleep);
    let (_, answer) = daemon.ask(&["status", &waits]);
    assert_eq!(answer["shares"], json!({"gpu": 21, "license": 1}));
    // Both reasons, and who has what is missing.
    let both = "waiting to start: the GPU share is not enough: it takes 21, and 80 of 100 are taken (jobs 1, 2); \
                the share of `license` is not enough: it takes 1, and 2 of 2 are taken (job 2)";
    assert_eq!(answer["reason"], both, "{answer}");
    let (_, machine) = daemon.ask(&["machine"]);
    let taken = json!({
        "gpu": {"total": 100, "taken": 80, "jobs": [1, 2]},
        "license": {"total": 2, "taken": 2, "jobs": [2]},
    });
    assert_eq!(machine["shares"], taken, "{machine}");
    let shown = daemon.run(&["machine"]).stdout;
    let shown = String::from_utf8(shown).unwrap();
    assert!(
        shown.contains("share license: 2 of 2 taken (job 2)"),
        "{shown}"
    );

    // One of them goes, and that is enough for the one that waits.
    daemon.ask(&["cancel", &small]);
    until("it runs", || daemon.state(&waits) == "running");
    // The next run may take another share, and says so if that can never be.
    let (code, answer) = daemon.ask(&["retry", &small, "--share", "license=3"]);
    assert_eq!((code, &answer["code"]), (1, &json!("bad_value")));
    let (code, answer) = daemon.ask(&["retry", &small, "--share", "license=1"]);
    assert_eq!(code, 0, "{answer}");
    let (_, answer) = daemon.ask(&["status", &small]);
    assert_eq!(answer["shares"], json!({"gpu": 30, "license": 1}));
    daemon.ask(&["cancel", &small]);
    daemon.ask(&["wait", &small]);
    let (code, answer) = daemon.ask(&["retry", &small, "--share", "license=0"]);
    assert_eq!((code, &answer["shares"]), (0, &json!({"gpu": 30})));

    for (share, says) in [
        ("gpu", "gpu=30"),
        ("gpu=0", "above 0"),
        ("gpu=-1", "above 0"),
        ("gpu=1.5", "whole number"),
        ("gpu=101", "only 100"),
        ("site=1", "no share `site`"),
    ] {
        let mut args = vec!["submit", "--mem", "0.01", "--gpu", "no", "--can-stop"];
        args.extend(["yes", "--share", share, "--", "/usr/bin/true"]);
        let output = daemon.run(&args);
        let text = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success() && text.contains(says), "{text}");
    }
    for job in [&half, &small, &waits] {
        daemon.ask(&["cancel", job]);
        daemon.ask(&["wait", job]);
    }
}

#[test]
fn how_busy_the_machine_is_can_be_seen_and_is_kept() {
    let mut daemon = Daemon::new("busy");
    let in_range = |pct: &Value| pct.as_f64().is_some_and(|pct| (0.0..=100.0).contains(&pct));
    // Nothing runs, so nobody has been reading.
    let (_, machine) = daemon.ask(&["machine"]);
    let load = &machine["load"];
    assert!(
        in_range(&load["cpu_pct"]) && in_range(&load["gpu_pct"]),
        "{load}"
    );
    let shown = String::from_utf8(daemon.run(&["machine"]).stdout).unwrap();
    assert!(shown.contains("busy: CPU about"), "{shown}");

    // Those who read, by number and parent. Other tests may have some, too.
    let readers = || -> Vec<(u32, u32)> {
        let mut ps = Command::new("/bin/ps");
        let output = ps.args(["-axo", "pid=,ppid=,command="]).output().unwrap();
        let output = String::from_utf8_lossy(&output.stdout).into_owned();
        let readers = output.lines().filter(|line| line.ends_with(" read-load"));
        let numbers = readers.map(|line| {
            let mut words = line.split_whitespace().map_while(|w| w.parse().ok());
            (words.next().unwrap(), words.next().unwrap())
        });
        numbers.collect()
    };
    let of = |daemon: &Daemon| {
        let own = daemon.process.as_ref().unwrap().id();
        readers().into_iter().find(|&(_, parent)| parent == own)
    };
    let is_gone = |reader: u32| readers().iter().all(|&(pid, _)| pid != reader);
    assert_eq!(of(&daemon), None);
    let count = common::odd("60.");
    let job = daemon.submit(&[], &["/bin/sleep", &count]);
    until("it is read", || {
        daemon.ask(&["status", &job]).1["load"]["at"].is_number()
    });
    let (first, _) = of(&daemon).unwrap();
    let (_, status) = daemon.ask(&["status", &job]);
    assert!(in_range(&status["load"]["cpu_pct"]), "{status}");
    // Something is lost if the scheduler ends in between, and that is said.
    daemon.crash();
    until("nobody reads for nobody", || is_gone(first));
    daemon.start();
    until("it is read again", || {
        daemon.ask(&["status", &job]).1["load"]["at"].is_number()
    });
    std::thread::sleep(std::time::Duration::from_secs(3));
    let (second, _) = of(&daemon).unwrap();
    daemon.ask(&["cancel", &job]);
    let (_, ended) = daemon.ask(&["wait", &job]);
    until("nobody reads when nothing runs", || is_gone(second));
    let load = &ended["load_of_run"];
    assert_eq!(load["incomplete"], true, "{ended}");
    assert!(ended["load"].is_null(), "{ended}");
    assert!(in_range(&load["cpu"]["mean_pct"]), "{ended}");
    assert!(
        (1..=10).contains(&load["cpu"]["secs"].as_u64().unwrap()),
        "{ended}"
    );
    let shown = String::from_utf8(daemon.run(&["status", &job]).stdout).unwrap();
    assert!(shown.contains("the scheduler was started again"), "{shown}");
}

/// The scheduler is killed right after a job has used the most, or before.
#[test]
fn the_most_that_a_job_has_used_is_known_after_a_crash() {
    let mut daemon = Daemon::new("peak");
    let submit = |daemon: &Daemon, script: &str| {
        daemon.submit(
            &["--mem", "0.5", "--kind", "short of it"],
            &["/usr/bin/python3", "-c", script],
        )
    };
    let peak_mb = |answer: &Value| number(&answer["peak_gb"]) * 1024.0;
    let end = |daemon: &Daemon, job: &str| {
        fs::write(daemon.folder.join("end"), "").unwrap();
        let (code, ended) = daemon.ask(&["wait", job]);
        assert_eq!(code, 0, "{ended}");
        // Nobody can be sure, so it does not count for what others are told.
        let advice = ended["advice"][0].as_str().unwrap();
        assert!(advice.contains("(0 of 3 successful runs"), "{advice}");
        fs::remove_file(daemon.folder.join("end")).unwrap();
        ended
    };

    // The process that has used it is gone, and macOS knows nothing any more.
    let child = "import subprocess, os, time\n\
                 subprocess.run(['/usr/bin/python3', '-c', 'import os, time\\n\
                 x = b\"x\" * 300_000_000\\n\
                 while not os.path.exists(\"leave\"): time.sleep(0.05)'])\n\
                 open('gone', 'w').close()\n\
                 while not os.path.exists('end'): time.sleep(0.05)";
    let job = submit(&daemon, child);
    // At most a tenth of what it has asked for is missing.
    until("nearly all of it is written down", || {
        let ledger = rusqlite::Connection::open(daemon.folder.join("home/ledger.db")).unwrap();
        let peak = "SELECT peak_mb FROM attempts WHERE job_id = ?1";
        let peak_mb = ledger.query_row(peak, [&job], |row| row.get::<_, i64>(0));
        peak_mb.is_ok_and(|mb| mb >= 235)
    });
    daemon.crash();
    fs::write(daemon.folder.join("leave"), "").unwrap();
    until("it is gone", || daemon.folder.join("gone").exists());
    daemon.start();
    let ended = end(&daemon, &job);
    assert!((235.0..350.0).contains(&peak_mb(&ended)), "{ended}");

    // It is used and given back while no scheduler is there at all.
    let alone = "import mmap, os, time\n\
                 open('ready', 'w').close()\n\
                 while not os.path.exists('go'): time.sleep(0.05)\n\
                 x = mmap.mmap(-1, 300_000_000)\n\
                 for i in range(300): x.write(b'x' * 1_000_000)\n\
                 x.close()\n\
                 open('back', 'w').close()\n\
                 while not os.path.exists('end'): time.sleep(0.05)";
    let job = submit(&daemon, alone);
    until("it is ready", || daemon.folder.join("ready").exists());
    daemon.crash();
    fs::write(daemon.folder.join("go"), "").unwrap();
    until("it was used", || daemon.folder.join("back").exists());
    daemon.start();
    until("it is measured", || {
        number(&daemon.ask(&["status", &job]).1["used_gb"]) > 0.0
    });
    let (_, status) = daemon.ask(&["status", &job]);
    assert!(number(&status["used_gb"]) * 1024.0 < 100.0, "{status}");
    let ended = end(&daemon, &job);
    assert!((286.0..350.0).contains(&peak_mb(&ended)), "{ended}");
}

#[test]
fn earlier_runs_of_the_same_kind_give_advice() {
    // One of them asks for 5 GB, which not every Mac has to spare.
    let daemon = Daemon::pretended("kind");
    // Long enough to be measured.
    let run = |mem: &str, id: &str| {
        let options = ["--mem", mem, "--kind", "count words", "--request-id", id];
        let job = daemon.submit(&options, &["/bin/sleep", "1.5"]);
        daemon.ask(&["wait", &job]).1
    };
    for (id, runs) in [("a", 1), ("b", 2)] {
        let ended = run("0.01", id);
        assert_eq!(ended["kind"], "count words", "{ended}");
        let advice = ended["advice"][0].as_str().unwrap();
        assert!(advice.contains("not enough data yet"), "{advice}");
        assert!(
            advice.contains(&format!("({runs} of 3 successful runs")),
            "{advice}"
        );
    }
    // The kind may be another one if a request is sent again.
    let again = ["--mem", "0.01", "--kind", "other", "--request-id", "a"];
    assert_eq!(daemon.submit(&again, &["/bin/sleep", "1.5"]), "1");
    assert!(
        daemon.ask(&["machine"]).1["advice"].is_null(),
        "not worth a word"
    );
    let ended = run("5", "c");
    let advice = ended["advice"][0].as_str().unwrap();
    assert!(advice.contains("1 GB would be about right"), "{advice}");
    let (_, machine) = daemon.ask(&["machine"]);
    let expected = json!([{"kind": "count words", "job": 3, "advice": [advice]}]);
    assert_eq!(machine["advice"], expected);
    // It is no alarm, and nobody is warned.
    assert_eq!(machine["alarms"], json!([]));
    let shown = String::from_utf8(daemon.run(&["machine"]).stdout).unwrap();
    assert!(
        shown.contains("kind count words (job 3): memory"),
        "{shown}"
    );
    let shown = String::from_utf8(daemon.run(&["status", "3"]).stdout).unwrap();
    assert!(
        shown.contains("  memory: it asks for 5.0 GB, but"),
        "{shown}"
    );
    let args = ["submit", "--mem", "1", "--gpu", "no", "--can-stop", "yes"];
    let args = [&args[..], &["--kind", " ", "--", "/usr/bin/true"]].concat();
    assert_eq!(daemon.ask(&args).1["code"], "bad_value");
}

/// Whoever asks for something that a scheduler does not know must hear that it
/// does not, instead of getting a job without it.
#[test]
fn what_the_scheduler_does_not_know_is_refused_and_not_overlooked() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;

    let daemon = Daemon::new("unknown");
    let ask = |protocol: u32, extra: Value| {
        let mut request = json!({
            "op": "submit", "command": ["/usr/bin/true"], "cwd": daemon.folder,
            "need_mb": 10, "stop_mb": null, "remind_secs": null, "level": "normal",
            "can_stop": true, "uses_gpu": false, "request_id": "a",
            "submitted_by": "tests", "env": {},
        });
        for (name, value) in extra.as_object().unwrap() {
            request[name] = value.clone();
        }
        let line = json!({"protocol": protocol, "version": "x", "request": request});
        let path = daemon.folder.join("home/smartqueue.sock");
        let mut client = UnixStream::connect(path).unwrap();
        client.write_all(format!("{line}\n").as_bytes()).unwrap();
        // First it says that the request has arrived.
        let mut answers = BufReader::new(client).lines().map(|line| {
            let line = line.unwrap();
            serde_json::from_str::<Value>(&line).unwrap()
        });
        answers.find(|a| a["received"].is_null()).unwrap()
    };
    let newest = smartqueue::proto::PROTOCOL;
    for (protocol, extra) in [
        (newest, json!({"speed": 3})),
        (1, json!({"speed": 3})),
        (newest + 1, json!({})),
    ] {
        let answer = ask(protocol, extra);
        assert_eq!(answer["error"]["code"], "version_mismatch", "{answer}");
    }
    assert_eq!(daemon.ask(&["list"]).1["totals"], json!({}));
    // What an earlier version asks for is still understood.
    let answer = ask(1, json!({}));
    assert!(answer["error"].is_null(), "{answer}");
    assert_eq!(daemon.ask(&["wait", "1"]).0, 0);
}

#[test]
fn whoever_asks_a_command_for_help_gets_it() {
    let daemon = Daemon::new("help");
    let said = daemon.run(&["submit", "--help"]);
    assert_eq!(said.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&said.stdout).contains("--can-stop yes|no"));
    // This one is meant for the command of the job.
    let options = ["--mem", "0.1", "--gpu", "no", "--can-stop", "yes"];
    let job = daemon.submit(&options, &["/bin/echo", "a\nb", "--help"]);
    let said = daemon.run(&["wait", &job]);
    let said = String::from_utf8_lossy(&said.stdout).into_owned();
    assert!(
        said.contains("\n  command: /bin/echo 'a b' --help\n"),
        "{said}"
    );
}

#[test]
fn a_job_without_output_does_not_look_like_a_fault() {
    let daemon = Daemon::new("silent");
    for (command, says) in [("true", "nothing was written"), ("echo", "")] {
        let options = ["--mem", "0.1", "--gpu", "no", "--can-stop", "yes"];
        let job = daemon.submit(&options, &[command]);
        daemon.run(&["wait", &job]);
        let logs = daemon.run(&["logs", &job]);
        let said = String::from_utf8_lossy(&logs.stderr).into_owned();
        assert_eq!(logs.status.code(), Some(0));
        assert!(
            says == said || !says.is_empty() && said.contains(says),
            "{command}: {said}"
        );
    }
}

#[test]
fn a_command_that_makes_no_sense_is_refused_with_a_reason() {
    let daemon = Daemon::new("sense");
    for (args, says) in [
        (
            &["submit", "--gpu", "no", "--can-stop", "yes", "--", "true"][..],
            "--mem",
        ),
        (
            &["submit", "--mem", "1", "--can-stop", "yes", "--", "true"],
            "--gpu",
        ),
        (
            &[
                "submit",
                "--mem",
                "1 KB",
                "--gpu",
                "no",
                "--can-stop",
                "yes",
                "--",
                "true",
            ],
            "size",
        ),
        (&["level", "1", "highest"], "highest"),
        (&["wait"], "which job"),
        (&["cancel", "one"], "not a job number"),
        (&["list", "--state", "happy"], "happy"),
        (&["frobnicate"], "frobnicate"),
    ] {
        let output = daemon.run(args);
        let text = String::from_utf8(output.stderr).unwrap();
        // 2 could be the exit code of the job.
        let code = if args == ["wait"] { 123 } else { 2 };
        assert_eq!(output.status.code(), Some(code), "{args:?}: {text}");
        assert!(
            text.lines().next().unwrap().contains(says),
            "{args:?}: {text}"
        );
    }
    let (code, answer) = daemon.ask(&["status", "7"]);
    assert_eq!((code, &answer["code"]), (1, &json!("not_found")));
    assert_eq!(
        daemon.ask(&["wait", "7"]).0,
        123,
        "1 could be its exit code"
    );
}

#[test]
fn a_job_that_writes_without_end_does_not_fill_the_disk() {
    use std::os::unix::fs::MetadataExt;
    let daemon = Daemon::new("chatty");
    let file = daemon.folder.join("home/config.toml");
    fs::write(&file, format!("{}log_max = \"2 MB\"\n", common::CONFIG)).unwrap();
    assert_eq!(daemon.ask(&["reload"]).0, 0);
    let script = "i=0; while [ $i -lt 40 ]; do head -c 500000 /dev/zero | tr '\\0' x; echo; \
                  i=$((i+1)); sleep 0.1; done; echo the end; exec sleep 600";
    let job = daemon.submit(&[], &["/bin/sh", "-c", script]);
    let log = daemon.file(&job, "attempt-1.log");
    until("it has written everything", || {
        let last = daemon.ask(&["logs", &job]).1;
        last["last_lines"]
            .as_array()
            .is_some_and(|l| l.last() == Some(&json!("the end")))
    });
    std::thread::sleep(std::time::Duration::from_millis(1_500));
    let now = fs::metadata(&log).unwrap();
    assert!(now.len() > 19_000_000, "{}", now.len());
    // macOS sets some space aside for a file that has just been growing.
    assert!(now.blocks() * 512 <= 4_000_000, "{}", now.blocks() * 512);
    daemon.ask(&["cancel", &job]);
    daemon.ask(&["wait", &job]);
}

/// Whoever is stopped half-way, or gets no turn on a busy machine, has asked
/// something and does not read the answer.
#[test]
fn a_client_that_does_not_read_holds_nobody_up() {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

    let daemon = Daemon::new("deaf");
    let long = format!(": {}", "x".repeat(20_000));
    let job = daemon.submit(&[], &["/bin/sh", "-c", &long]);
    daemon.ask(&["wait", &job]);
    let ask = json!({
        "protocol": smartqueue::proto::PROTOCOL,
        "version": "",
        "request": {"op": "status", "job": 1},
    });
    let clients: Vec<UnixStream> = (0..5)
        .map(|_| {
            let mut client =
                UnixStream::connect(daemon.folder.join("home/smartqueue.sock")).unwrap();
            client.write_all(format!("{ask}\n").as_bytes()).unwrap();
            client
        })
        .collect();
    std::thread::sleep(Duration::from_millis(100));
    let asked = Instant::now();
    daemon.ask(&["list"]);
    let secs = asked.elapsed().as_secs_f64();
    drop(clients);
    assert!(secs < 1.0, "everybody else waited for {secs:.1} seconds");
}

/// For example a program for looking into databases, with a change that has
/// not been saved yet.
#[test]
fn if_somebody_else_has_locked_the_ledger_the_scheduler_still_answers() {
    use std::time::{Duration, Instant};

    let daemon = Daemon::new("locked");
    let jobs: Vec<String> = (0..5)
        .map(|_| daemon.submit(&[], &["/bin/sleep", "2"]))
        .collect();
    until("all of them run", || {
        jobs.iter().all(|job| daemon.state(job) == "running")
    });
    let other = rusqlite::Connection::open(daemon.folder.join("home/ledger.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    // They end meanwhile, and that cannot be written down.
    std::thread::sleep(Duration::from_secs(4));
    let mut longest = 0.0_f64;
    for _ in 0..3 {
        let asked = Instant::now();
        daemon.run(&["machine"]);
        longest = longest.max(asked.elapsed().as_secs_f64());
    }
    other.execute_batch("COMMIT").unwrap();
    for job in &jobs {
        assert_eq!(daemon.ask(&["wait", job]).0, 0);
    }
    assert!(longest < 5.0, "one round took {longest:.1} seconds");
}

#[test]
fn whoever_sends_too_much_is_told_so() {
    let daemon = Daemon::new("much");
    // Each of them takes two bytes on the way.
    let long = "\"".repeat(600_000);
    let options = ["--mem", "0.01", "--gpu", "no", "--can-stop", "yes", "--"];
    let args = [&["submit"][..], &options, &["/bin/echo", &long]].concat();
    let (code, answer) = daemon.ask(&args);
    assert_eq!(
        (code, &answer["code"]),
        (1, &json!("bad_value")),
        "{answer}"
    );
}

#[test]
fn whoever_reads_the_load_holds_nothing_and_ends_at_once() {
    use std::io::Read;
    let mut shell = Command::new("/bin/sh");
    // The one that reads gets the end of our pipe as well, as if two programs
    // had been started at the same moment.
    let script = "exec 8<&0; \"$1\" read-load <&8 8<&- 9>&1 >/dev/null & echo started";
    shell.args(["-c", script, "sh", env!("CARGO_BIN_EXE_smartqueue")]);
    shell.stdin(std::process::Stdio::piped());
    shell.stdout(std::process::Stdio::piped());
    let mut shell = shell.spawn().unwrap();
    let input = shell.stdin.take().unwrap();
    let mut output = shell.stdout.take().unwrap();
    let (tell, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        output.read_to_string(&mut text).unwrap();
        tell.send(text).unwrap();
    });
    // It goes on reading, but this pipe has ended for us.
    let limit = std::time::Duration::from_secs(20);
    let text = answer.recv_timeout(limit);
    assert_eq!(text.as_deref(), Ok("started\n"));
    drop(input);
    shell.wait().unwrap();

    // Nobody is there from the beginning, so it does not even begin.
    let mut nobody = Command::new(env!("CARGO_BIN_EXE_smartqueue"));
    nobody.arg("read-load").stdin(std::process::Stdio::null());
    let output = nobody.output().unwrap();
    assert!(output.status.success());
    let lines = String::from_utf8(output.stdout).unwrap().lines().count();
    assert!(lines < 5, "{lines}");
}
