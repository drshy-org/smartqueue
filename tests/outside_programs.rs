//! Whoever asks why a job waits for memory hears which other programs have it.
//! To find that out takes a while and costs something, so it is only done if
//! somebody asks, and not every time.

mod common;

use std::ffi::{CStr, c_char, c_int, c_void};
use std::fs;
use std::io::Write;
use std::thread;
use std::time::{Duration, Instant};

use common::{CONFIG, Daemon, until};
use serde_json::{Value, json};

#[test]
#[ignore = "this is the scheduler of the other tests"]
fn scheduler() {
    common::pretended::serve();
}

/// How the standard library starts a program. Every look at the others starts
/// `top` once, so this counts the looks, in the scheduler above. `top` itself
/// may take seconds, and what counts here is the time between two looks. So
/// something quick takes its place, and the processes of root are missing.
///
/// # Safety
/// As for the real one.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn posix_spawnp(
    pid: *mut libc::pid_t,
    program: *const c_char,
    actions: *const c_void,
    attributes: *const c_void,
    args: *const *mut c_char,
    env: *const *mut c_char,
) -> c_int {
    unsafe {
        let mut program = program;
        if CStr::from_ptr(program) == c"/usr/bin/top" {
            program = c"/usr/bin/true".as_ptr();
            let looks = fs::File::options().append(true).create(true).open("looks");
            // In one piece, so that two never end up in the same line.
            let _ = looks.and_then(|mut f| f.write_all(format!("{}\n", now_ms()).as_bytes()));
        }
        // All programs here are named with their whole path, so there is
        // nothing to search for.
        libc::posix_spawn(pid, program, actions.cast(), attributes.cast(), args, env)
    }
}

fn now_ms() -> u64 {
    use smartqueue::ports::Clock;
    smartqueue::mac::clock::SystemClock.elapsed_ms()
}

/// When the scheduler has looked.
fn looks(daemon: &Daemon) -> Vec<u64> {
    let text = fs::read_to_string(daemon.folder.join("looks")).unwrap_or_default();
    text.lines().map(|l| l.parse().unwrap()).collect()
}

/// A look begins at least so long after the one before it has ended.
const PAUSE_MS: u64 = 5_000;

fn assert_not_too_often(looks: &[u64]) {
    let pauses: Vec<u64> = looks.windows(2).map(|w| w[1] - w[0]).collect();
    assert!(pauses.iter().all(|p| *p >= PAUSE_MS), "{pauses:?}");
}

/// It does not fit as long as others use so much.
fn crowded(tag: &str) -> (Daemon, String) {
    let daemon = Daemon::pretended(tag);
    daemon.claim(50_000, 1);
    let job = daemon.submit(&["--mem", "30 GB"], &["/usr/bin/true"]);
    until("it is known what it waits for", || {
        let (_, list) = daemon.ask(&["list"]);
        list["queued"][0]["short_by_gb"].is_number()
    });
    (daemon, job)
}

fn named(answer: &Value) -> usize {
    answer["outside"].as_array().map_or(0, Vec::len)
}

#[test]
fn whoever_asks_again_and_again_makes_it_look_only_now_and_then() {
    let (daemon, job) = crowded("often");
    let begun = Instant::now();
    for _ in 0..100 {
        let (_, answer) = daemon.ask(&["status", &job]);
        assert_eq!(named(&answer), 3, "{answer}");
    }
    let took = begun.elapsed();
    let first = looks(&daemon);
    println!("100 answers in {took:?}, looked at {first:?}");
    assert!(!first.is_empty(), "it has not looked at all");
    assert_not_too_often(&first);

    // A hundred at the same time are no reason to look more often either.
    thread::scope(|scope| {
        for _ in 0..100 {
            scope.spawn(|| assert_eq!(named(&daemon.ask(&["status", &job]).1), 3));
        }
    });
    // And what it says does not get old.
    let begun = Instant::now();
    while begun.elapsed() < Duration::from_secs(16) {
        daemon.ask(&["status", &job]);
        thread::sleep(Duration::from_millis(50));
    }
    let all = looks(&daemon);
    println!("looked at {all:?}");
    assert_not_too_often(&all);
    assert!(all.len() >= first.len() + 2, "it does not look again");
}

#[test]
fn if_nobody_asks_it_never_looks() {
    let (daemon, job) = crowded("never");
    // Neither do these questions need it.
    thread::sleep(Duration::from_secs(8));
    daemon.ask(&["list"]);
    daemon.ask(&["machine"]);
    assert_eq!(daemon.ask(&["wait", &job, "--timeout", "3"]).0, 124);
    assert_eq!(looks(&daemon), [0; 0], "nobody has asked about the job");
    daemon.claim(8_192, 1);
    assert_eq!(daemon.ask(&["wait", &job]).0, 0);
    let (_, answer) = daemon.ask(&["status", &job]);
    assert_eq!((named(&answer), looks(&daemon).len()), (0, 0), "{answer}");
}

/// What other programs use has nothing to do with it if a GPU job waits for
/// another one.
#[test]
fn a_job_that_does_not_wait_for_memory_is_no_reason_to_look() {
    let daemon = Daemon::pretended("gpu");
    // How much macOS lets the GPU use is not made up, and may be less than 5 GB.
    let config = format!("{CONFIG}gpu_slots = 2\ngpu_mem_limit = \"2 GB\"\n");
    fs::write(daemon.folder.join("home/config.toml"), config).unwrap();
    until("it is known what the GPU may use", || {
        daemon.ask(&["reload"]).0 == 0 && daemon.ask(&["machine"]).1["gpu"]["slots"] == 2
    });
    let on_gpu = ["--gpu", "yes", "--mem", "1.5 GB"];
    let first = daemon.submit(&on_gpu, &["/bin/sleep", "60"]);
    until("it runs", || daemon.state(&first) == "running");
    let second = daemon.submit(&on_gpu, &["/usr/bin/true"]);
    let mut answer = json!(null);
    until("it says what it waits for", || {
        answer = daemon.ask(&["status", &second]).1;
        answer["reason"]
            .as_str()
            .is_some_and(|r| r.contains("GPU jobs together"))
    });
    daemon.ask(&["cancel", &first]);
    daemon.ask(&["wait", &second]);
    assert_eq!((named(&answer), looks(&daemon).len()), (0, 0), "{answer}");
}
