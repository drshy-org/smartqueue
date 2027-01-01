//! The files in a job's folder that several roles read or write. An older
//! supervisor may still be running when the daemon is replaced, so fields may
//! be added but not renamed or removed.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::core::model::{Ending, JobId, Level};
use crate::core::shares::Shares;

/// Everything that was submitted, except the environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spec {
    pub ledger_id: String,
    pub job: JobId,
    pub request_id: String,
    pub command: Vec<String>,
    pub cwd: String,
    pub need_mb: u64,
    pub stop_mb: Option<u64>,
    pub remind_secs: Option<u64>,
    pub level: Level,
    pub can_stop: bool,
    pub uses_gpu: bool,
    /// Missing if an earlier version has written this.
    #[serde(default)]
    pub shares: Option<Shares>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub submitted_by: String,
    pub submitted_at: i64,
}

pub type Environment = BTreeMap<String, String>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopFile {
    pub grace_secs: u32,
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultFile {
    pub ending: Ending,
    pub ended_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusedFile {
    pub why: String,
}

/// How a supervisor exits. Only a hint: what counts is in the files.
pub mod exit {
    pub const DONE: i32 = 0;
    /// Another copy holds the lock, or this run is no longer the current one.
    pub const REFUSED: i32 = 10;
    /// Nothing was started because the disk would not take the files.
    pub const DISK: i32 = 11;
    pub const SETUP: i32 = 12;
}
