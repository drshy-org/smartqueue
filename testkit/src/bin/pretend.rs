//! The real program on a machine that does not exist: the scheduler, the
//! supervisors and the commands are the real ones, only the readings come from
//! a file. So running short of memory can be tested without anybody else on
//! this machine noticing.
//!
//! The file is `machine.json` beside the program and may be changed at any
//! time. Our own jobs are measured as they are, and count against the memory
//! that the file claims to exist.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;
use smartqueue::mac::{proc, sys};
use smartqueue::paths::Home;
use smartqueue::ports::{Memory, MemoryReader};
use smartqueue::{cli, daemon};

const USAGE: &str = "machine.json beside the program:
  {\"total_mb\": 4096, \"outside_mb\": 800}      what other programs are said to use
  \"pressure\": 1, 2 or 4                      default 1
  \"pages_back_per_sec\", \"swap_mb\"            default 0
  \"unreadable\": true                         the readings fail
  \"hangs\": true                              the readings never come
  \"fatal\": true                              the scheduler crashes whenever it starts a job
  \"gpu_limit_mb\"                             what macOS is said to let the GPU use
  \"boot_id\"                                  another one: the machine has restarted";

struct Machine(PathBuf);

impl Machine {
    /// Is there as soon as the scheduler has to crash.
    fn crash(&self) -> PathBuf {
        self.0.with_file_name("crash-now")
    }

    fn read(&self) -> io::Result<Value> {
        let text = std::fs::read(&self.0)?;
        serde_json::from_slice(&text).map_err(io::Error::other)
    }
}

/// Whatever has been started by one of our jobs, with the value of the marker.
/// Each process only has to be asked once.
#[derive(Default)]
struct Seen {
    marked: HashMap<(u64, i32), bool>,
    pages_back: f64,
    last: Option<Instant>,
}

struct Pretend {
    machine: Machine,
    /// A folder of ours, so that jobs of other schedulers do not count.
    jobs: PathBuf,
    seen: RefCell<Seen>,
}

impl Pretend {
    /// The first job has written down which ledger it belongs to.
    fn ledger(&self) -> Option<String> {
        let folder = std::fs::read_dir(&self.jobs).ok()?.flatten().next()?;
        let spec = std::fs::read(folder.path().join("spec.json")).ok()?;
        find_text(&serde_json::from_slice(&spec).ok()?, "ledger_id")
    }

    fn used_by_jobs(&self) -> io::Result<u64> {
        let Some(ledger) = self.ledger() else {
            return Ok(0);
        };
        let table = proc::all()?;
        let mut seen = self.seen.borrow_mut();
        let start = format!("{ledger}:");
        let mut sum = 0;
        let mut now = HashMap::new();
        for process in table {
            let key = (process.ident.unique, process.version);
            let ours = seen.marked.get(&key).copied().unwrap_or_else(|| {
                proc::marker(process.ident.pid).is_some_and(|m| m.starts_with(&start))
            });
            now.insert(key, ours);
            if ours {
                sum += proc::footprint(process.ident.pid).unwrap_or(0);
            }
        }
        seen.marked = now;
        Ok(sum)
    }
}

fn find_text(value: &Value, name: &str) -> Option<String> {
    let inside = value.get("value").unwrap_or(value);
    inside.get(name)?.as_str().map(str::to_owned)
}

impl MemoryReader for Pretend {
    fn read(&self) -> io::Result<Memory> {
        if std::fs::remove_file(self.machine.crash()).is_ok() {
            // Not `abort`, because then macOS writes a report about it.
            std::process::exit(70);
        }
        let mut machine = self.machine.read()?;
        while machine["hangs"] == true {
            std::thread::sleep(Duration::from_millis(100));
            machine = self.machine.read()?;
        }
        let number = |name: &str, usual| machine[name].as_u64().unwrap_or(usual);
        if machine["unreadable"] == true {
            return Err(io::Error::other("the readings are said to fail"));
        }
        let total = number("total_mb", 4096) << 20;
        let used = (number("outside_mb", 0) << 20) + self.used_by_jobs()?;
        let mut seen = self.seen.borrow_mut();
        let now = Instant::now();
        let passed = seen
            .last
            .replace(now)
            .map_or(0.0, |t| (now - t).as_secs_f64());
        #[allow(clippy::cast_precision_loss)]
        let rate = number("pages_back_per_sec", 0) as f64;
        seen.pages_back += rate * passed;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let decompressions = seen.pages_back as u64;
        Ok(Memory {
            total,
            available: total.saturating_sub(used),
            swap_used: number("swap_mb", 0) << 20,
            pressure: number("pressure", 1),
            decompressions,
            ..Memory::default()
        })
    }
}

fn beside(program: &Path) -> Machine {
    Machine(program.with_file_name("machine.json"))
}

fn main() {
    let program = std::env::current_exe().expect("a program knows where it is");
    let machine = beside(&program);
    let values = match machine.read() {
        Ok(values) => values,
        Err(error) => {
            eprintln!("{}: {error}\n{USAGE}", machine.0.display());
            std::process::exit(2);
        }
    };
    if let Some(id) = values["boot_id"].as_str() {
        sys::pretend_boot_id(id);
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some("gpu-limit") => {
            if let Some(mb) = values["gpu_limit_mb"].as_u64() {
                println!("{mb}");
                0
            } else {
                println!("this machine is said not to tell");
                1
            }
        }
        Some("run-attempt") if values["fatal"] == true => {
            // The scheduler shall not survive this, and nothing has started.
            std::fs::write(machine.crash(), "").expect("a place for a sign");
            std::thread::sleep(Duration::from_secs(4));
            70
        }
        Some("daemon") => {
            let home = Home::from_env().expect("SMARTQUEUE_HOME says where");
            let memory = Pretend {
                machine,
                jobs: home.jobs(),
                seen: RefCell::default(),
            };
            let service = args.iter().any(|a| a == "--service");
            daemon::run(&home, program, service, memory)
        }
        _ => cli::main(),
    };
    std::process::exit(code);
}
