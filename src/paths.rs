//! Where everything is kept.

use std::path::{Path, PathBuf};

use crate::core::model::JobId;
use crate::name::{HOME_ENV, NAME};

#[derive(Clone, Debug)]
pub struct Home(PathBuf);

impl Home {
    pub fn new(path: PathBuf) -> Self {
        Home(path)
    }

    pub fn from_env() -> Result<Self, String> {
        if let Some(path) = std::env::var_os(HOME_ENV).filter(|p| !p.is_empty()) {
            let path = PathBuf::from(path);
            return if path.is_absolute() {
                Ok(Home(path))
            } else {
                Err(format!("{HOME_ENV} must be an absolute path"))
            };
        }
        match std::env::var_os("HOME").filter(|p| !p.is_empty()) {
            Some(home) => Ok(Home(Path::new(&home).join(format!(".{NAME}")))),
            None => Err("HOME is not set".into()),
        }
    }

    pub fn root(&self) -> &Path {
        &self.0
    }
    pub fn config(&self) -> PathBuf {
        self.0.join("config.toml")
    }
    /// The settings in use. Only `reload` changes them.
    pub fn applied_config(&self) -> PathBuf {
        self.0.join("config.applied.toml")
    }
    pub fn ledger(&self) -> PathBuf {
        self.0.join("ledger.db")
    }
    /// The ledger as it was before a newer version has added something to it.
    pub fn ledger_before_upgrade(&self) -> PathBuf {
        self.0.join("ledger.before-upgrade.db")
    }
    /// How far the ledger had got, see `sqlite::Mark`.
    pub fn mark(&self) -> PathBuf {
        self.0.join("ledger.mark")
    }
    /// What was wrong with the ledger, see `sqlite::note_damage`.
    pub fn damage(&self) -> PathBuf {
        self.0.join("ledger.damage")
    }
    /// The file with the settings as it was before `setup` has renewed the
    /// comments in it, see `comments`.
    pub fn config_before_upgrade(&self) -> PathBuf {
        self.0.join("config.before-upgrade.toml")
    }
    /// Only there to be deleted when the disk is full.
    pub fn spare(&self) -> PathBuf {
        self.0.join("spare")
    }
    /// What launchd starts, see `setup`.
    pub fn program(&self) -> PathBuf {
        self.0.join(NAME)
    }
    /// The one before, for as long as nobody knows whether the new one works.
    pub fn program_before(&self) -> PathBuf {
        self.0.join(format!("{NAME}.before"))
    }
    /// Where the command is that people type, see `command`.
    pub fn command(&self) -> PathBuf {
        self.0.join("command.json")
    }
    pub fn scheduler_lock(&self) -> PathBuf {
        self.0.join("scheduler.lock")
    }
    pub fn socket(&self) -> PathBuf {
        self.0.join(format!("{NAME}.sock"))
    }
    pub fn logs(&self) -> PathBuf {
        self.0.join("logs")
    }
    /// What the scheduler itself has to say.
    pub fn own_log(&self) -> PathBuf {
        self.logs().join("scheduler.log")
    }
    /// Every signal that any part of the program sends, one per line.
    pub fn signal_log(&self) -> PathBuf {
        self.logs().join("signals.jsonl")
    }
    pub fn jobs(&self) -> PathBuf {
        self.0.join("jobs")
    }
    pub fn job(&self, id: JobId) -> JobDir {
        JobDir(self.jobs().join(id.to_string()))
    }
}

#[derive(Clone, Debug)]
pub struct JobDir(PathBuf);

impl JobDir {
    pub fn root(&self) -> &Path {
        &self.0
    }
    pub fn spec(&self) -> PathBuf {
        self.0.join("spec.json")
    }
    pub fn env(&self) -> PathBuf {
        self.0.join("env.json")
    }
    pub fn current(&self) -> PathBuf {
        self.0.join("current")
    }
    pub fn lock(&self) -> PathBuf {
        self.0.join("job.lock")
    }
    pub fn procs(&self) -> PathBuf {
        self.0.join("procs.json")
    }
    pub fn start(&self, n: u32) -> PathBuf {
        self.0.join(format!("attempt-{n}.start.json"))
    }
    pub fn main(&self, n: u32) -> PathBuf {
        self.0.join(format!("attempt-{n}.main.json"))
    }
    pub fn log(&self, n: u32) -> PathBuf {
        self.0.join(format!("attempt-{n}.log"))
    }
    pub fn stop(&self, n: u32) -> PathBuf {
        self.0.join(format!("attempt-{n}.stop.json"))
    }
    pub fn result_tmp(&self, n: u32) -> PathBuf {
        self.0.join(format!("attempt-{n}.result.tmp"))
    }
    pub fn result(&self, n: u32) -> PathBuf {
        self.0.join(format!("attempt-{n}.result.json"))
    }
    pub fn refused(&self, n: u32) -> PathBuf {
        self.0.join(format!("attempt-{n}.refused.json"))
    }
}
