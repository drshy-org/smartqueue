use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use super::disk;
use super::spawn::{Place, Spawn, is_crowded, spawn};
use crate::core::model::JobId;
use crate::core::reconcile::Paper;
use crate::files::{RefusedFile, ResultFile, StopFile};
use crate::name::{HOME_ENV, RUN};
use crate::paths::Home;
use crate::ports::{Executor, NoLaunch, Papers, Reaped, StopOrder};

pub struct MacExecutor {
    home: Home,
    /// A path that stays valid across upgrades, so not one with a version in it.
    program: PathBuf,
    children: Vec<(i32, JobId, u32)>,
}

impl MacExecutor {
    pub fn new(home: Home, program: PathBuf) -> Self {
        MacExecutor {
            home,
            program,
            children: Vec::new(),
        }
    }

    fn set_current(&self, job: JobId, n: u32) -> io::Result<()> {
        disk::replace(&self.home.job(job).current(), format!("{n}\n").as_bytes())
    }
}

/// `current` when no run may start.
pub const NO_RUN: u32 = 0;

/// Stands there instead if the job is to run again. See `Executor::note_retry`.
pub const AGAIN: &str = "again";

/// Signals a supervisor handles. They stay blocked while it starts up, so that
/// an early one waits instead of killing it.
pub const SUPERVISOR_SIGNALS: [i32; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

impl Executor for MacExecutor {
    fn is_complete(&self, job: JobId) -> bool {
        let dir = self.home.job(job);
        let is_gone = |path: PathBuf| {
            let looked = std::fs::symlink_metadata(path);
            looked.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        };
        !is_gone(dir.spec()) && !is_gone(dir.env())
    }

    fn launch(&mut self, job: JobId, n: u32, log_max_mb: u64) -> Result<i32, NoLaunch> {
        self.set_current(job, n).map_err(|error| {
            if disk::is_full(&error) || is_crowded(&error) {
                NoLaunch::Anybody(error)
            } else {
                NoLaunch::Job(error)
            }
        })?;
        let args: Vec<OsString> = vec![
            self.program.clone().into(),
            RUN.into(),
            job.to_string().into(),
            n.to_string().into(),
            log_max_mb.to_string().into(),
        ];
        let mut env = vec![(HOME_ENV.into(), self.home.root().into())];
        if let Some(user_home) = std::env::var_os("HOME") {
            env.push(("HOME".into(), user_home));
        }
        let pid = spawn(&Spawn {
            program: &self.program,
            args: &args,
            env: &env,
            cwd: std::path::Path::new("/"),
            place: Place::OwnSession,
            blocked: &SUPERVISOR_SIGNALS,
            output: None,
            keep: &[],
        })
        .map_err(NoLaunch::Anybody)?;
        self.children.push((pid, job, n));
        Ok(pid)
    }

    fn shorten_log(&mut self, job: JobId, n: u32, log_max_mb: u64) -> io::Result<()> {
        let log = std::fs::File::options()
            .write(true)
            .open(self.home.job(job).log(n))?;
        disk::keep_end(&log, log_max_mb << 20).map(|_| ())
    }

    fn withdraw(&mut self, job: JobId) -> io::Result<()> {
        match self.set_current(job, NO_RUN) {
            // Without its folder no run of this job can start.
            Err(_) if !self.home.job(job).root().exists() => Ok(()),
            done => done,
        }
    }

    fn restore(&mut self, job: JobId, n: u32) -> io::Result<()> {
        self.set_current(job, n)
    }

    fn note_retry(&mut self, job: JobId) {
        let current = self.home.job(job).current();
        // Nobody needs it as long as all goes well.
        let _ = disk::replace(&current, format!("{AGAIN}\n").as_bytes());
    }

    fn papers(&self, job: JobId, n: u32) -> io::Result<Papers> {
        let dir = self.home.job(job);
        Ok(Papers {
            start: disk::read_sealed_json(&dir.start(n))?,
            refused: match disk::read_json::<RefusedFile>(&dir.refused(n))? {
                Paper::Read(file) => Some(file.why),
                Paper::Unreadable => Some("unreadable".into()),
                Paper::Missing => None,
            },
            result: match disk::read_json::<ResultFile>(&dir.result(n))? {
                Paper::Read(file) => Paper::Read(file.ending),
                Paper::Unreadable => Paper::Unreadable,
                Paper::Missing => Paper::Missing,
            },
        })
    }

    fn write_stop(&mut self, job: JobId, n: u32, order: StopOrder) -> io::Result<()> {
        let file = StopFile {
            grace_secs: order.grace_secs,
            force: order.force,
        };
        disk::replace(&self.home.job(job).stop(n), &disk::to_json(&file)?)
    }

    fn reap(&mut self) -> Vec<Reaped> {
        let mut reaped = Vec::new();
        self.children.retain(|&(pid, job, n)| {
            let mut status = 0;
            // SAFETY: waits only for a child that this process started.
            let got = unsafe { libc::waitpid(pid, &raw mut status, libc::WNOHANG) };
            if got == 0 {
                return true;
            }
            let code = (got == pid && libc::WIFEXITED(status)).then(|| libc::WEXITSTATUS(status));
            reaped.push(Reaped { job, n, code });
            false
        });
        reaped
    }

    fn forget_environment(&mut self, job: JobId) {
        let _ = std::fs::remove_file(self.home.job(job).env());
    }

    fn free_disk_mb(&self) -> io::Result<u64> {
        Ok(disk::space(self.home.root())?.free_mb)
    }
}
