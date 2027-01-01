//! The scheduler has no room for another open file, for example because very
//! many wait for their results.

use std::fs::{self, File};

use smartqueue::mac::exec::MacExecutor;
use smartqueue::mac::spawn::is_crowded;
use smartqueue::paths::Home;
use smartqueue::ports::{Executor, NoLaunch};

#[test]
fn no_room_for_another_open_file_is_not_the_fault_of_a_job() {
    let folder = std::env::temp_dir().join(format!("open-files-{}", std::process::id()));
    let home = Home::new(folder.clone());
    fs::create_dir_all(home.job(1).root()).unwrap();
    let mut exec = MacExecutor::new(home, "/usr/bin/false".into());
    // SAFETY: only this process gets a lower limit.
    unsafe {
        let mut limit: libc::rlimit = std::mem::zeroed();
        assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit), 0);
        limit.rlim_cur = 64;
        assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit), 0);
    }
    let mut open = Vec::new();
    while let Ok(file) = File::open("/dev/null") {
        open.push(file);
    }
    let answer = exec.launch(1, 1, 100);
    drop(open);
    let _ = fs::remove_dir_all(&folder);
    match answer {
        Err(NoLaunch::Anybody(_)) => {}
        Err(NoLaunch::Job(error)) => panic!(
            "held against the job: {error} (counts as no room elsewhere: {})",
            is_crowded(&error)
        ),
        Ok(pid) => panic!("started process {pid}"),
    }
}
