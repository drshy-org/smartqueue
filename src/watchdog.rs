//! Ends the program if the thread that looks after the jobs does not come
//! round any more. launchd starts it again, and the jobs do not notice.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use crate::logbook;
use crate::mac::clock::SystemClock;
use crate::ports::Clock;

const LIMIT_MS: u64 = 60_000;
const RESTING: u64 = 0;

/// When the present round has begun, by the clock that stands still while the
/// machine is asleep.
#[derive(Clone, Default)]
pub struct Rounds(Arc<AtomicU64>);

impl Rounds {
    pub fn begin(&self) {
        self.0.store(SystemClock.awake_ms(), Ordering::Relaxed);
    }

    /// Waiting for something to happen may take as long as it likes.
    pub fn rest(&self) {
        self.0.store(RESTING, Ordering::Relaxed);
    }

    fn takes_ms(&self) -> u64 {
        match self.0.load(Ordering::Relaxed) {
            RESTING => 0,
            begun => SystemClock.awake_ms().saturating_sub(begun),
        }
    }
}

pub fn watch(rounds: Rounds) -> io::Result<()> {
    let name = thread::Builder::new().name("watchdog".into());
    name.stack_size(128 * 1024).spawn(move || {
        while rounds.takes_ms() < LIMIT_MS {
            thread::sleep(Duration::from_secs(2));
        }
        logbook::line("stopping: nothing has moved for a minute");
        logbook::finish();
        // No good-byes: whoever is stuck may hold something that they need.
        // SAFETY: always is.
        unsafe { libc::_exit(1) };
    })?;
    Ok(())
}
