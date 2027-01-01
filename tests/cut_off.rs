//! A write was cut off half-way, for each kind of file in the folder of a job:
//! what is left is a temporary file, half of the content, or nothing. Then the
//! scheduler starts again, with its ledger or without it.

mod common;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use common::{Daemon, until};
use serde_json::Value;

/// All that `JobDir` names, for the first run.
const FILES: [&str; 12] = [
    "spec.json",
    "env.json",
    "current",
    "job.lock",
    "procs.json",
    "attempt-1.start.json",
    "attempt-1.main.json",
    "attempt-1.log",
    "attempt-1.stop.json",
    "attempt-1.result.tmp",
    "attempt-1.result.json",
    "attempt-1.refused.json",
];

/// Without these nobody knows what to run.
fn is_needed_to_start(file: &str) -> bool {
    ["spec.json", "env.json"].contains(&file)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Cut {
    /// It had not taken its place yet, so what was there before still is.
    Temporary,
    Half,
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum What {
    /// Has never run, and waits.
    Waits,
    /// Its first run has failed, and it waits for the second one.
    WaitsAgain,
    Runs,
    /// The same, and it is cancelled afterwards.
    IsCancelled,
    HasEnded,
}

struct Job {
    id: String,
    what: What,
    file: &'static str,
    /// What was said about it before.
    before: Value,
}

struct Round {
    daemon: Daemon,
    cut: Cut,
    with_ledger: bool,
    jobs: Vec<Job>,
    /// Holds the only place for GPU jobs until the file `go` is there.
    first: String,
}

/// Notes each start in a file of its own, and ends when the file `go` is there,
/// or after a minute.
fn until_go(code: i32) -> String {
    format!(
        "echo start >> starts-$name; i=0; while [ ! -e go ] && [ $i -lt 120 ]; do \
         i=$((i+1)); echo beat >> beats-$name; sleep 0.5; done; exit {code}"
    )
}

/// Fails the first time.
const TWICE: &str = "echo start >> starts-$name; [ $(wc -l < starts-$name) -gt 1 ] || exit 7";

impl Round {
    fn submit(&mut self, what: What, file: &'static str) {
        let name = format!("{what:?}-{file}");
        let (gpu, script) = match what {
            What::Waits | What::WaitsAgain => ("yes", TWICE.to_owned()),
            What::Runs | What::IsCancelled => ("no", until_go(6)),
            What::HasEnded => ("no", TWICE.to_owned()),
        };
        let script = format!("name={name}; {script}");
        let id = self
            .daemon
            .submit(&["--gpu", gpu], &["/bin/sh", "-c", &script]);
        self.jobs.push(Job {
            id,
            what,
            file,
            before: Value::Null,
        });
    }

    fn begin(tag: &str, cut: Cut) -> Self {
        let daemon = Daemon::new(tag);
        let settings = format!("{}gpu_slots = 1\n", common::CONFIG);
        fs::write(daemon.folder.join("home/config.toml"), settings).unwrap();
        assert_eq!(daemon.ask(&["reload"]).0, 0);
        let mut round = Round {
            daemon,
            cut,
            with_ledger: true,
            jobs: Vec::new(),
            first: String::new(),
        };
        for file in FILES {
            round.submit(What::WaitsAgain, file);
            round.submit(What::HasEnded, file);
        }
        for job in &round.jobs {
            assert_eq!(round.daemon.ask(&["wait", &job.id]).0, 7);
        }
        let script = format!("name=first; {}", until_go(0));
        round.first = round
            .daemon
            .submit(&["--gpu", "yes"], &["/bin/sh", "-c", &script]);
        until("the only place is taken", || {
            round.daemon.state(&round.first) == "running"
        });
        for file in FILES {
            round.submit(What::Runs, file);
            round.submit(What::IsCancelled, file);
        }
        // The others have no more files than these.
        for file in ["spec.json", "env.json", "current"] {
            round.submit(What::Waits, file);
        }
        let mut jobs = std::mem::take(&mut round.jobs);
        for job in &mut jobs {
            match job.what {
                What::Waits => {}
                What::WaitsAgain => {
                    assert_eq!(round.daemon.ask(&["retry", &job.id]).1["state"], "queued");
                }
                What::HasEnded => {}
                What::Runs | What::IsCancelled => until("it runs", || {
                    round.daemon.read(&job.id, "procs.json").contains("known")
                        && round.starts(job) == 1
                }),
            }
            job.before = round.daemon.ask(&["status", &job.id]).1;
        }
        round.jobs = jobs;
        round
    }

    fn name(job: &Job) -> String {
        format!("{:?}-{}", job.what, job.file)
    }

    fn lines(&self, kind: &str, job: &Job) -> usize {
        let path = self
            .daemon
            .folder
            .join(format!("{kind}-{}", Self::name(job)));
        fs::read_to_string(path).unwrap_or_default().lines().count()
    }

    fn starts(&self, job: &Job) -> usize {
        self.lines("starts", job)
    }

    /// Everything that belongs to the job is as if its last write had been cut
    /// off.
    fn cut_off(&self) {
        for job in &self.jobs {
            let path = self.daemon.file(&job.id, job.file);
            let whole = match (fs::read(&path), job.file) {
                (Ok(data), _) => data,
                (Err(_), "attempt-1.stop.json") => br#"{"grace_secs":10,"force":false}"#.to_vec(),
                (Err(_), "attempt-1.refused.json") => br#"{"why":"nobody"}"#.to_vec(),
                (Err(_), _) => b"1\n".to_vec(),
            };
            let half = &whole[..whole.len() / 2];
            let temporary = |tag: &str| -> PathBuf {
                path.with_file_name(format!("{}.{tag}.4711.0", job.file))
            };
            match self.cut {
                Cut::Temporary if job.file == "attempt-1.start.json" => {
                    fs::write(temporary("new"), half).unwrap();
                }
                Cut::Temporary => fs::write(temporary("tmp"), half).unwrap(),
                Cut::Half => fs::write(&path, half).unwrap(),
                Cut::Empty => fs::write(&path, "").unwrap(),
            }
        }
    }

    fn end_and_begin_again(&mut self, with_ledger: bool) {
        self.with_ledger = with_ledger;
        self.daemon.crash();
        self.cut_off();
        if !with_ledger {
            fs::remove_file(self.daemon.folder.join("home/ledger.db")).unwrap();
        }
        self.daemon.start();
    }

    /// Whether the file itself is of no use any more.
    fn is_damaged(&self, job: &Job, file: &str) -> bool {
        self.cut != Cut::Temporary && job.file == file
    }

    /// This file is only there if somebody has ordered it, and without a ledger
    /// nothing else says so. It is obeyed even if it cannot be read.
    fn is_told_to_stop(&self, job: &Job) -> bool {
        !self.with_ledger && self.is_damaged(job, "attempt-1.stop.json")
    }

    fn cannot_start(&self, job: &Job) -> bool {
        self.cut != Cut::Temporary && is_needed_to_start(job.file)
    }

    /// Whatever runs goes on, and can be stopped, whatever has happened to its
    /// files. `wrong`: where to say what is not as it should be.
    fn check_those_that_run(&self, wrong: &mut Vec<String>) {
        let running = |job: &&Job| [What::Runs, What::IsCancelled].contains(&job.what);
        for job in self.jobs.iter().filter(running) {
            if self.is_told_to_stop(job) {
                let (code, now) = self.daemon.ask(&["wait", &job.id, "--timeout", "30"]);
                let said = now["reason"].as_str().unwrap_or_default();
                if code != 122 || !said.contains("was being stopped") || self.starts(job) != 1 {
                    wrong.push(format!("{}: {code}: {now}", Self::name(job)));
                }
                continue;
            }
            let (_, now) = self.daemon.ask(&["status", &job.id]);
            if now["state"] != "running" || now["attempt"] != 1 {
                wrong.push(format!(
                    "{}: it runs, and is said to be {now}",
                    Self::name(job)
                ));
            }
        }
        let of = |what| {
            let chosen = move |j: &&Job| j.what == what && !self.is_told_to_stop(j);
            self.jobs.iter().filter(chosen)
        };
        let cancelled = || of(What::IsCancelled);
        for job in cancelled() {
            self.daemon.ask(&["cancel", &job.id]);
        }
        for job in cancelled() {
            let (code, now) = self.daemon.ask(&["wait", &job.id, "--timeout", "30"]);
            if code != 120 {
                wrong.push(format!("{}: cancelled, and {code}: {now}", Self::name(job)));
            }
        }
        let stopped = || {
            self.jobs
                .iter()
                .filter(|j| j.what == What::IsCancelled || self.is_told_to_stop(j))
        };
        let beats = || {
            stopped()
                .map(|j| self.lines("beats", j))
                .collect::<Vec<_>>()
        };
        let before = beats();
        std::thread::sleep(Duration::from_millis(1_500));
        if beats() != before {
            wrong.push("somebody who was stopped still runs".into());
        }
        fs::write(self.daemon.folder.join("go"), "").unwrap();
        for job in of(What::Runs) {
            let (code, now) = self.daemon.ask(&["wait", &job.id, "--timeout", "30"]);
            if (code, &now["attempt"]) != (6, &1.into()) || self.starts(job) != 1 {
                wrong.push(format!(
                    "{}: started {} times, it ends with {code}: {now}",
                    Self::name(job),
                    self.starts(job)
                ));
            }
        }
        assert_eq!(self.daemon.ask(&["wait", &self.first]).0, 0);
    }
}

fn with_its_ledger(tag: &str, cut: Cut) {
    let mut round = Round::begin(tag, cut);
    round.end_and_begin_again(true);
    let mut wrong = Vec::new();
    for job in &round.jobs {
        let (_, mut now) = round.daemon.ask(&["status", &job.id]);
        let mut before = job.before.clone();
        for answer in [&mut now, &mut before] {
            let answer = answer.as_object_mut().unwrap();
            // What goes on by itself, and what was in the log.
            for changing in [
                "waited_secs",
                "ran_secs",
                "quiet_secs",
                "used_gb",
                "reason",
                "note",
            ] {
                answer.remove(changing);
            }
            if job.file == "attempt-1.log" {
                answer.remove("last_lines");
            }
        }
        if job.what == What::HasEnded && now != before {
            wrong.push(format!(
                "{}: it was {before}, and now {now}",
                Round::name(job)
            ));
        }
        if now["state"] != before["state"] {
            wrong.push(format!("{}: it is said to be {now}", Round::name(job)));
        }
    }
    round.check_those_that_run(&mut wrong);
    for job in &round.jobs {
        let name = Round::name(job);
        let before = usize::from(job.what == What::WaitsAgain);
        if ![What::Waits, What::WaitsAgain].contains(&job.what) {
            continue;
        }
        let (code, now) = round.daemon.ask(&["wait", &job.id, "--timeout", "60"]);
        let starts = round.starts(job);
        let fine = if round.cannot_start(job) {
            let said = now["reason"].as_str().unwrap_or_default();
            now["state"] == "failed" && starts == before && said.contains("submit it again")
        } else {
            // The first time it always fails.
            code == if job.what == What::Waits { 7 } else { 0 } && starts == before + 1
        };
        if !fine {
            wrong.push(format!("{name}: started {starts} times, {code}: {now}"));
        }
    }
    for job in round.jobs.iter().filter(|j| j.what == What::HasEnded) {
        assert_eq!(round.starts(job), 1, "{} ran again", Round::name(job));
    }
    assert!(wrong.is_empty(), "{cut:?}: {wrong:#?}");
}

fn without_its_ledger(tag: &str, cut: Cut) {
    let mut round = Round::begin(tag, cut);
    round.end_and_begin_again(false);
    let mut wrong = Vec::new();
    for job in &round.jobs {
        let (_, now) = round.daemon.ask(&["status", &job.id]);
        let state = now["state"].as_str().unwrap_or_default();
        let fine = match job.what {
            What::Runs | What::IsCancelled if round.is_told_to_stop(job) => {
                ["stopping", "interrupted"].contains(&state)
            }
            What::Runs | What::IsCancelled => state == "running",
            What::Waits => state == "interrupted",
            // Which run the result belongs to is only in that file.
            What::WaitsAgain if round.is_damaged(job, "current") => {
                ["interrupted", "failed"].contains(&state)
            }
            What::WaitsAgain => state == "interrupted",
            What::HasEnded if round.is_damaged(job, "attempt-1.result.json") => {
                state == "interrupted"
            }
            What::HasEnded => state == "failed" && now["exit_code"] == 7,
        };
        if !fine {
            wrong.push(format!("{}: it is said to be {now}", Round::name(job)));
        }
    }
    round.check_those_that_run(&mut wrong);
    // Nobody can say whether they were still to run, so they do not by
    // themselves, not even now that there is room.
    std::thread::sleep(Duration::from_secs(1));
    for job in &round.jobs {
        let before = usize::from(job.what != What::Waits);
        if round.starts(job) != before {
            wrong.push(format!("{}: it was started", Round::name(job)));
        }
    }
    for job in &round.jobs {
        if ![What::Waits, What::WaitsAgain].contains(&job.what) {
            continue;
        }
        round.daemon.ask(&["retry", &job.id]);
        let (code, now) = round.daemon.ask(&["wait", &job.id, "--timeout", "60"]);
        let fine = if round.cannot_start(job) {
            now["state"] == "failed"
        } else {
            code == if job.what == What::Waits { 7 } else { 0 }
        };
        if !fine {
            wrong.push(format!("{}: after a retry {code}: {now}", Round::name(job)));
        }
    }
    assert!(wrong.is_empty(), "{cut:?}: {wrong:#?}");
}

#[test]
fn a_temporary_file_that_was_left_changes_nothing() {
    with_its_ledger("tmp", Cut::Temporary);
}

#[test]
fn half_a_file_matters_only_to_whoever_still_needs_it() {
    with_its_ledger("half", Cut::Half);
}

#[test]
fn an_empty_file_matters_only_to_whoever_still_needs_it() {
    with_its_ledger("empty", Cut::Empty);
}

#[test]
fn a_new_ledger_is_not_misled_by_temporary_files() {
    without_its_ledger("tmp-new", Cut::Temporary);
}

#[test]
fn a_new_ledger_is_not_misled_by_half_a_file() {
    without_its_ledger("half-new", Cut::Half);
}

#[test]
fn a_new_ledger_is_not_misled_by_an_empty_file() {
    without_its_ledger("empty-new", Cut::Empty);
}
