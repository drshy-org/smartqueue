use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::load::Moment;
use crate::ports::Clock;

unsafe extern "C" {
    fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
}

/// Both clocks, one right after the other.
pub fn moment() -> Moment {
    // SAFETY: no arguments that could be invalid.
    unsafe {
        Moment {
            awake_ns: clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW),
            elapsed_ns: clock_gettime_nsec_np(libc::CLOCK_MONOTONIC_RAW),
        }
    }
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn elapsed_ms(&self) -> u64 {
        // Keeps counting while the machine sleeps, unlike `Instant`.
        // SAFETY: no arguments that could be invalid.
        unsafe { clock_gettime_nsec_np(libc::CLOCK_MONOTONIC_RAW) / 1_000_000 }
    }

    fn awake_ms(&self) -> u64 {
        // SAFETY: as above.
        unsafe { clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW) / 1_000_000 }
    }

    fn wall_ms(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
    }
}
