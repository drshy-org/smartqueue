//! The program's name, in one place. Renaming the program means changing the
//! package name in `Cargo.toml` and the constants in this file.

pub const NAME: &str = env!("CARGO_PKG_NAME");
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Set for every command we start, as `<ledger id>:<job>:<run>`.
/// Scripts rely on this name and format, so it must not change.
pub const JOB_ENV: &str = "SMARTQUEUE_JOB";

/// What the scheduler starts for each run of a job: ourselves, with this word.
pub const RUN: &str = "run-attempt";

/// What launchd calls the scheduler.
pub const LABEL: &str = concat!(env!("CARGO_PKG_NAME"), ".scheduler");
/// Another name for it. Needed for a scheduler with a folder of its own.
pub const LABEL_ENV: &str = "SMARTQUEUE_LABEL";

/// Points every role at the same folder instead of the one in `$HOME`.
pub const HOME_ENV: &str = "SMARTQUEUE_HOME";
