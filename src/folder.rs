//! The folder in which everything is kept. Somebody may have named one that is
//! in use for something else, so a file in it says that it is ours. Without
//! that file nothing is written to it and nothing in it is removed.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

use crate::core::model::JobId;
use crate::name::NAME;
use crate::paths::Home;
use crate::sqlite::HIGHEST_JOB;

/// The file that says that the folder is ours.
pub fn sign(home: &Home) -> PathBuf {
    home.root().join(format!(".{NAME}"))
}

/// The sign may have got lost, but nobody else has all of these. The ledger
/// may be what has got lost as well.
pub fn is_ours(home: &Home) -> bool {
    let traces = [home.ledger(), home.mark(), home.own_log()];
    fs::symlink_metadata(sign(home)).is_ok_and(|m| m.is_file())
        || home.jobs().exists()
            && home.applied_config().exists()
            && traces.iter().any(|path| path.exists())
}

/// May everything be kept in this folder? Yes if it is ours already, or new,
/// or if there is nothing in it but the settings that somebody has prepared.
pub fn check(home: &Home) -> Result<(), String> {
    if is_ours(home) {
        return Ok(());
    }
    let here = home.root().display();
    let list = match fs::read_dir(home.root()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        list => list.map_err(|error| format!("{here}: {error}"))?,
    };
    let harmless = [
        "config.toml",
        // The `uninstall` of an older version does not know these two.
        "config.before-upgrade.toml",
        "ledger.before-upgrade.db",
        ".DS_Store",
        ".localized",
    ];
    let other = list
        .flatten()
        .map(|item| item.file_name())
        .find(|name| !harmless.iter().any(|h| OsStr::new(h) == name));
    match other {
        None => Ok(()),
        Some(name) => Err(format!(
            "{here} is in use for something else ({} is in it); choose a folder that is new or empty",
            name.to_string_lossy()
        )),
    }
}

pub fn put_sign(home: &Home) -> io::Result<()> {
    if sign(home).exists() {
        return Ok(());
    }
    let text = format!("Everything in this folder belongs to {NAME}.\n");
    fs::write(sign(home), text)
}

/// Make it ours.
pub fn claim(home: &Home) -> Result<(), String> {
    check(home)?;
    let make = || -> io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(home.root())?;
        fs::set_permissions(home.root(), fs::Permissions::from_mode(0o700))?;
        put_sign(home)?;
        builder.create(home.logs())?;
        builder.create(home.jobs())
    };
    make().map_err(|error| format!("{}: {error}", home.root().display()))
}

/// The numbers of all jobs that have a folder.
pub fn jobs(home: &Home) -> io::Result<Vec<JobId>> {
    let items = match fs::read_dir(home.jobs()) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        items => items?,
    };
    let mut jobs = Vec::new();
    for item in items {
        let item = item?;
        // Anything else in there is not ours to judge.
        let name = item.file_name();
        let job = name.to_str().and_then(|name| {
            let job: JobId = name.parse().ok()?;
            ((1..=HIGHEST_JOB).contains(&job) && name == job.to_string()).then_some(job)
        });
        if let Some(job) = job
            && item.file_type()?.is_dir()
        {
            jobs.push(job);
        }
    }
    jobs.sort_unstable();
    Ok(jobs)
}

/// What a file in the folder of a job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// What its command has written.
    Output,
    /// What we know about the job.
    Record,
    /// Left by a write that was cut off, or by the Finder, which does that
    /// wherever somebody has looked.
    Litter,
}

/// By its name, see [`crate::paths::JobDir`]. `None`: somebody else has put it
/// there.
pub fn kind(name: &str) -> Option<Kind> {
    if [".DS_Store", ".localized"].contains(&name) {
        return Some(Kind::Litter);
    }
    if let Some(name) = cut_off(name) {
        return kind(name).map(|_| Kind::Litter);
    }
    match run_and_rest(name) {
        Some((_, "log")) => Some(Kind::Output),
        Some((
            _,
            "start.json" | "main.json" | "stop.json" | "result.tmp" | "result.json"
            | "refused.json",
        )) => Some(Kind::Record),
        Some(_) => None,
        None => ["spec.json", "env.json", "current", "job.lock", "procs.json"]
            .contains(&name)
            .then_some(Kind::Record),
    }
}

/// `attempt-12.log` belongs to run 12.
fn run_and_rest(name: &str) -> Option<(u32, &str)> {
    let (n, rest) = name.strip_prefix("attempt-")?.split_once('.')?;
    let is_number = n.bytes().all(|b| b.is_ascii_digit());
    Some((n.parse().ok().filter(|_| is_number)?, rest))
}

/// The run that has left this file, or 0.
pub fn run_of(name: &str) -> u32 {
    let is_ours = kind(name).is_some();
    run_and_rest(name).map_or(0, |(n, _)| if is_ours { n } else { 0 })
}

/// If this was left by a write that was cut off, the name that it was to get.
pub fn cut_off(name: &str) -> Option<&str> {
    [".tmp.", ".new."].iter().find_map(|tag| {
        let (name, rest) = name.rsplit_once(tag)?;
        let is_number = rest.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        (is_number && !rest.is_empty()).then_some(name)
    })
}

/// What the folder of a job says about it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traces {
    /// Nobody can say what is in it.
    pub unreadable: bool,
    pub is_empty: bool,
    /// There is more than output, and more than what others have put there.
    pub is_known: bool,
    /// It has been accepted: a submission that was cut off leaves less.
    pub is_accepted: bool,
    /// The highest run that has left anything.
    pub last_run: u32,
}

pub fn traces(home: &Home, job: JobId) -> Traces {
    let mut found = Traces {
        is_empty: true,
        ..Traces::default()
    };
    let list = || -> io::Result<Vec<_>> { fs::read_dir(home.job(job).root())?.collect() };
    let files = match list() {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return found,
        Err(_) => {
            return Traces {
                unreadable: true,
                is_empty: false,
                is_known: true,
                is_accepted: true,
                last_run: 0,
            };
        }
    };
    for file in files {
        let name = file.file_name();
        let name = name.to_string_lossy();
        found.is_empty = false;
        let is_record = kind(&name) == Some(Kind::Record);
        let is_first = ["spec.json", "env.json"].contains(&&*name);
        found.is_known |= is_record;
        found.is_accepted |= is_record && !is_first;
        found.last_run = found.last_run.max(run_of(&name));
    }
    found
}

/// Somebody has copied the folder of another job to look at it later.
pub fn is_copy(home: &Home, job: JobId) -> bool {
    let spec = fs::read(home.job(job).spec()).ok();
    let spec: Option<serde_json::Value> = spec.and_then(|s| serde_json::from_slice(&s).ok());
    let number = spec.and_then(|spec| spec["job"].as_i64());
    number.is_some_and(|number| number != job)
}

/// Whether anything is known about any job. What `uninstall --keep-logs` has
/// left does not count: that is only output.
pub fn holds_jobs(home: &Home) -> io::Result<bool> {
    let jobs = jobs(home)?;
    Ok(jobs.into_iter().any(|job| traces(home, job).is_known))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;

    #[test]
    fn a_folder_that_is_in_use_is_left_alone() {
        let folder = TempDir::new("claim");
        let home = Home::new(folder.path().join("home"));
        assert!(check(&home).is_ok(), "a new one");
        fs::create_dir(home.root()).unwrap();
        fs::write(home.config(), "").unwrap();
        assert!(check(&home).is_ok(), "settings that somebody has prepared");
        fs::write(home.config_before_upgrade(), "").unwrap();
        fs::write(home.ledger_before_upgrade(), "").unwrap();
        assert!(check(&home).is_ok(), "what an older `uninstall` leaves");
        fs::write(home.root().join("ledger.xlsx"), "x").unwrap();
        let why = claim(&home).unwrap_err();
        assert!(why.contains("ledger.xlsx"), "{why}");
        assert!(!home.jobs().exists() && !is_ours(&home));
        fs::remove_file(home.root().join("ledger.xlsx")).unwrap();
        claim(&home).unwrap();
        // From then on it does not matter what else is in there.
        fs::write(home.root().join("notes.txt"), "x").unwrap();
        claim(&home).unwrap();
        let mode = fs::metadata(home.root()).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn every_file_that_we_write_is_known_as_ours() {
        let job = Home::new("/x".into()).job(7);
        let name = |path: PathBuf| path.file_name().unwrap().to_str().unwrap().to_owned();
        let records = [
            job.spec(),
            job.env(),
            job.current(),
            job.lock(),
            job.procs(),
            job.start(12),
            job.main(12),
            job.stop(12),
            job.result_tmp(12),
            job.result(12),
            job.refused(12),
        ];
        for path in records {
            let name = name(path);
            assert_eq!(kind(&name), Some(Kind::Record), "{name}");
            let half = format!("{name}.tmp.71.3");
            assert_eq!(kind(&half), Some(Kind::Litter), "{half}");
        }
        assert_eq!(kind(&name(job.log(12))), Some(Kind::Output));
        for other in [
            "notes.txt",
            "attempt-1.log.gz",
            "attempt-+1.log",
            "attempt-x.log",
            "attempt-1.txt",
            "notes.tmp.1",
            "spec.json.tmp.mine",
            "",
        ] {
            assert_eq!(kind(other), None, "{other}");
        }
    }

    #[test]
    fn output_alone_is_no_job() {
        let folder = TempDir::new("holds");
        let home = Home::new(folder.path().to_owned());
        assert!(!holds_jobs(&home).unwrap());
        fs::create_dir_all(home.job(1).root()).unwrap();
        fs::write(home.jobs().join(".DS_Store"), "x").unwrap();
        fs::write(home.job(1).log(1), "x").unwrap();
        assert!(!holds_jobs(&home).unwrap());
        fs::write(home.job(1).spec(), "{}").unwrap();
        assert!(holds_jobs(&home).unwrap());
    }

    #[test]
    fn a_job_folder_that_cannot_be_read_says_nothing_about_the_others() {
        let folder = TempDir::new("holds-odd");
        let home = Home::new(folder.path().to_owned());
        for job in [1, 2] {
            fs::create_dir_all(home.job(job).root()).unwrap();
            fs::write(home.job(job).spec(), "{}").unwrap();
        }
        let mode = |mode| {
            let first = home.job(1);
            fs::set_permissions(first.root(), fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(0o000);
        let holds = holds_jobs(&home);
        mode(0o700);
        assert!(holds.as_ref().is_ok_and(|h| *h), "{holds:?}");
    }

    #[test]
    fn output_that_somebody_has_looked_at_is_still_no_job() {
        let folder = TempDir::new("holds-finder");
        let home = Home::new(folder.path().to_owned());
        fs::create_dir_all(home.job(1).root()).unwrap();
        fs::write(home.job(1).log(1), "x").unwrap();
        fs::write(home.job(1).root().join(".DS_Store"), "x").unwrap();
        assert!(!holds_jobs(&home).unwrap());
    }
}
