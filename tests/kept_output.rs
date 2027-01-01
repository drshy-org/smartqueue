//! A scheduler that begins next to what is left of an earlier one.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use common::{CONFIG, Daemon};
use smartqueue::folder;
use smartqueue::mac::sys;
use smartqueue::paths::Home;

fn answers(daemon: &Daemon) -> bool {
    let limit = Instant::now() + Duration::from_secs(15);
    while Instant::now() < limit {
        if daemon.run(&["machine"]).status.success() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

/// `uninstall --keep-logs` has left the output of job 1, somebody has looked at
/// it in the Finder, and then the queue is installed again.
#[test]
fn it_works_again_next_to_output_that_somebody_has_looked_at() {
    let folder = std::env::temp_dir().join(format!("sq-kept-{}", &sys::random_id()[..6]));
    let home = Home::new(folder.join("home"));
    folder::claim(&home).unwrap();
    fs::create_dir(home.job(1).root()).unwrap();
    fs::write(home.job(1).log(1), "precious").unwrap();
    fs::write(home.job(1).root().join(".DS_Store"), "x").unwrap();
    let mut daemon = Daemon::in_folder(fs::canonicalize(folder).unwrap());
    daemon.start();
    let job = daemon.submit(&[], &["/usr/bin/true"]);
    let (_, answer) = daemon.ask(&["wait", &job, "--timeout", "10"]);
    let reload = daemon.run(&["reload"]);
    let reload = String::from_utf8_lossy(&reload.stderr).into_owned();
    let (_, old) = daemon.ask(&["status", "1"]);
    assert_eq!(
        answer["state"], "succeeded",
        "{}\nreload: {reload}\njob 1: {}",
        answer["reason"], old["reason"]
    );
}

/// The ledger is healthy, and one old folder cannot be read.
#[test]
fn one_folder_that_cannot_be_read_does_not_keep_the_scheduler_from_starting() {
    let mut daemon = Daemon::new("odd");
    assert!(CONFIG.contains("disk_min"));
    for _ in 0..2 {
        let job = daemon.submit(&[], &["/usr/bin/true"]);
        daemon.ask(&["wait", &job]);
    }
    daemon.crash();
    let odd = daemon.folder.join("home/jobs/1");
    fs::set_permissions(&odd, fs::Permissions::from_mode(0o000)).unwrap();
    daemon.launch();
    let fine = answers(&daemon);
    let ended = daemon.process.as_mut().unwrap().try_wait().unwrap();
    fs::set_permissions(&odd, fs::Permissions::from_mode(0o700)).unwrap();
    let log = fs::read_to_string(daemon.folder.join("log")).unwrap_or_default();
    if ended.is_some() {
        // There is nothing left to crash.
        daemon.process = None;
    }
    assert!(fine, "it has ended with {ended:?}:\n{log}");
}
