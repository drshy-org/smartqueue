//! A task that uses exactly as much memory, time and processes as it is told.
//!
//! It always ends by itself, and never takes more than its cap.

use std::io::Write;
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const USAGE: &str = "fake-task [--seconds S] [--exit CODE] [--cap-mb MB]
  [--mb MB]              memory to take
  [--mb-per-sec R]       how fast (default: at once)
  [--steady S]           then hold still for S seconds
  [--then-mb-per-sec R]  and grow at this rate up to the cap
  [--children N]         child processes, each with the same memory options
  [--setsid]             children leave for a session of their own
  [--ignore-term]        take no notice of SIGTERM
  [--slow-end S]         end so many whole seconds after SIGTERM
  [--evidence FILE]      add a line there while alive
  [--show]               print the working folder and the environment";

#[derive(Clone)]
struct Plan {
    seconds: f64,
    exit: i32,
    cap_mb: usize,
    mb: usize,
    mb_per_sec: f64,
    steady: f64,
    then_mb_per_sec: f64,
    children: u32,
    setsid: bool,
    ignore_term: bool,
    slow_end: u32,
    evidence: Option<String>,
    show: bool,
}

fn read_plan() -> Result<Plan, String> {
    let mut plan = Plan {
        seconds: 120.0,
        exit: 0,
        cap_mb: 1024,
        mb: 0,
        mb_per_sec: f64::INFINITY,
        steady: 0.0,
        then_mb_per_sec: 0.0,
        children: 0,
        setsid: false,
        ignore_term: false,
        slow_end: 0,
        evidence: None,
        show: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(name) = args.next() {
        let mut value = || args.next().ok_or(format!("{name} needs a value"));
        fn number<T: std::str::FromStr>(text: String) -> Result<T, String> {
            text.parse().map_err(|_| format!("{text} is not a number"))
        }
        match name.as_str() {
            "--seconds" => plan.seconds = number(value()?)?,
            "--exit" => plan.exit = number(value()?)?,
            "--cap-mb" => plan.cap_mb = number(value()?)?,
            "--mb" => plan.mb = number(value()?)?,
            "--mb-per-sec" => plan.mb_per_sec = number(value()?)?,
            "--steady" => plan.steady = number(value()?)?,
            "--then-mb-per-sec" => plan.then_mb_per_sec = number(value()?)?,
            "--children" => plan.children = number(value()?)?,
            "--evidence" => plan.evidence = Some(value()?),
            "--setsid" => plan.setsid = true,
            "--ignore-term" => plan.ignore_term = true,
            "--slow-end" => plan.slow_end = number(value()?)?,
            "--show" => plan.show = true,
            _ => return Err(format!("unknown option {name}\n{USAGE}")),
        }
    }
    // Ten minutes is the longest any test needs.
    plan.seconds = plan.seconds.min(600.0);
    Ok(plan)
}

static SLOW_END: AtomicU32 = AtomicU32::new(0);

extern "C" fn end_slowly(signal: libc::c_int) {
    // SAFETY: all three may be called in a signal handler.
    unsafe {
        libc::sleep(SLOW_END.load(Ordering::Relaxed));
        libc::_exit(128 + signal);
    }
}

fn main() {
    let plan = match read_plan() {
        Ok(plan) => plan,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    if plan.ignore_term {
        // SAFETY: ignoring a signal needs no handler.
        unsafe { libc::signal(libc::SIGTERM, libc::SIG_IGN) };
    } else if plan.slow_end > 0 {
        SLOW_END.store(plan.slow_end, Ordering::Relaxed);
        // SAFETY: the handler only does what a handler may do.
        unsafe { libc::signal(libc::SIGTERM, end_slowly as *const () as libc::sighandler_t) };
    }
    if plan.show {
        println!(
            "folder: {}",
            std::env::current_dir().unwrap_or_default().display()
        );
        let mut env: Vec<_> = std::env::vars_os().collect();
        env.sort();
        for (key, value) in env {
            println!("env: {}={}", key.to_string_lossy(), value.to_string_lossy());
        }
    }
    let begun = Instant::now();
    let note = |what: &str| {
        if let Some(path) = &plan.evidence {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default();
            let line = format!("{} {} {what}\n", now.as_millis(), std::process::id());
            let file = std::fs::OpenOptions::new()
                .append(true)
                .create(true)
                .open(path);
            let _ = file.and_then(|mut f| f.write_all(line.as_bytes()));
        }
    };
    note("start");
    for _ in 0..plan.children {
        start_child(&plan);
    }
    let mut held: Vec<Vec<u8>> = Vec::new();
    let mut next_beat = 0.0;
    loop {
        let now = begun.elapsed().as_secs_f64();
        if now >= plan.seconds {
            break;
        }
        while held.len() < wanted_mb(&plan, now) {
            held.push(random_megabyte());
        }
        if now >= next_beat {
            note("alive");
            next_beat = now + 0.2;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    note("end");
    println!(
        "done after {:.1} s with {} MB",
        begun.elapsed().as_secs_f64(),
        held.len()
    );
    std::process::exit(plan.exit);
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn wanted_mb(plan: &Plan, now: f64) -> usize {
    let first = (now * plan.mb_per_sec).min(plan.mb as f64);
    let filled_at = if plan.mb_per_sec.is_finite() {
        plan.mb as f64 / plan.mb_per_sec
    } else {
        0.0
    };
    let growing = (now - filled_at - plan.steady).max(0.0) * plan.then_mb_per_sec;
    let first = if plan.mb_per_sec.is_finite() {
        first
    } else {
        plan.mb as f64
    };
    ((first + growing) as usize).min(plan.cap_mb)
}

/// macOS compresses memory, and zeros would take up almost nothing.
fn random_megabyte() -> Vec<u8> {
    let mut data = vec![0u8; 1 << 20];
    // SAFETY: fills exactly the buffer.
    unsafe { libc::arc4random_buf(data.as_mut_ptr().cast(), data.len()) };
    data
}

fn start_child(plan: &Plan) {
    use std::os::unix::process::CommandExt;
    let Ok(program) = std::env::current_exe() else {
        return;
    };
    let mut child = Command::new(program);
    child
        .args(["--seconds", &plan.seconds.to_string()])
        .args(["--mb", &plan.mb.to_string()])
        .args(["--cap-mb", &plan.cap_mb.to_string()]);
    if plan.ignore_term {
        child.arg("--ignore-term");
    }
    if plan.setsid {
        // SAFETY: `setsid` may be called between fork and exec.
        unsafe {
            child.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
    }
    let _ = child.spawn();
}
