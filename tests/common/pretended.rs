//! A scheduler on a machine that does not exist, so that nobody has to use up
//! the memory of this one. The program of the test starts once more and is that
//! scheduler. Only its readings are made up; the supervisors and the commands
//! are the real ones.
//!
//! Each file with such tests needs this, which is not a test:
//!
//! ```ignore
//! #[test]
//! #[ignore = "this is the scheduler of the other tests"]
//! fn scheduler() {
//!     common::pretended::serve();
//! }
//! ```

use std::fs;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use smartqueue::daemon;
use smartqueue::mac::sys;
use smartqueue::paths::Home;
use smartqueue::ports::{Memory, MemoryReader};

use super::Daemon;

const TOTAL_MB: u64 = 65_536;
/// Names the file with the readings.
const MACHINE: &str = "PRETENDED_MACHINE";

struct Readings(PathBuf);

impl MemoryReader for Readings {
    fn read(&self) -> io::Result<Memory> {
        let text = fs::read_to_string(&self.0)?;
        let mut numbers = text.split_whitespace().filter_map(|n| n.parse().ok());
        let (Some(outside_mb), Some(pressure)) = (numbers.next(), numbers.next()) else {
            return Err(io::Error::other(format!("not a reading: {text:?}")));
        };
        Ok(Memory {
            total: TOTAL_MB << 20,
            available: TOTAL_MB.saturating_sub(outside_mb) << 20,
            pressure,
            ..Memory::default()
        })
    }
}

/// Be the scheduler, if that is what this program was started for.
pub fn serve() {
    let Some(machine) = std::env::var_os(MACHINE) else {
        return;
    };
    let home = Home::from_env().expect("the test has said where");
    let program = PathBuf::from(env!("CARGO_BIN_EXE_smartqueue"));
    std::process::exit(daemon::run(&home, program, false, Readings(machine.into())));
}

impl Daemon {
    /// With 64 GB, of which other programs use 8 GB.
    pub fn pretended(tag: &str) -> Self {
        let mut daemon = Daemon::prepare(tag);
        daemon.claim(8_192, 1);
        daemon.start();
        daemon
    }

    /// From now on other programs use this much, and macOS says that memory is
    /// so short: 1 not at all, 2 a little, 4 very much.
    pub fn claim(&self, outside_mb: u64, pressure: u64) {
        let new = self.machine().with_extension("new");
        fs::write(&new, format!("{outside_mb} {pressure}")).unwrap();
        fs::rename(new, self.machine()).unwrap();
    }

    pub(super) fn machine(&self) -> PathBuf {
        self.folder.join("machine")
    }

    pub(super) fn scheduler_on_that_machine(&self) -> Command {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["scheduler", "--exact", "--ignored", "--nocapture"])
            .env("SMARTQUEUE_HOME", self.folder.join("home"))
            .env(MACHINE, self.machine())
            .current_dir(&self.folder)
            .stdout(Stdio::null());
        // The first thread is not ours, and would get to see what the
        // scheduler waits for.
        let block = || {
            sys::block_signals(&[libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGCHLD]);
            Ok(())
        };
        // SAFETY: it may be called between fork and exec.
        unsafe { command.pre_exec(block) };
        command
    }
}
