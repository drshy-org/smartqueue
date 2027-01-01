//! Installing and removing. Whatever `setup` adds, `uninstall` takes away
//! again: the registration with launchd and its file, our folder, and the command
//! itself if that is proven to be ours, see [`crate::command`]. The settings of
//! other programs are none of our business.
//!
//! launchd and the supervisors start a copy of it that is in our folder. macOS kills whatever runs from a file that somebody has written over,
//! and `cp` does that when a new version is put in the place of the old one.

use std::collections::HashSet;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::clean::GOING;
use crate::client;
use crate::command;
use crate::core::model::{JobId, Level, State};
use crate::core::shares::Shares;
use crate::folder::{self, Kind};
use crate::mac::disk::{self, Prepared};
use crate::mac::{lock, proc, sys};
use crate::name::{HOME_ENV, LABEL, LABEL_ENV, NAME, VERSION};
use crate::paths::Home;
use crate::ports::Store;
use crate::proto::{MachineReply, Reply, Request, Submit};
use crate::settings;
use crate::spare::Spare;
use crate::sqlite::SqliteStore;

/// A long ledger may have to be put together again first.
const PATIENCE: Duration = Duration::from_secs(120);
/// It usually takes some thousandths of a second.
const LAUNCHD_PATIENCE: Duration = Duration::from_secs(60);

macro_rules! out {
    ($($part:tt)*) => {{
        let _ = writeln!(io::stdout(), $($part)*);
    }};
}

/// The scheduler as launchd knows it.
struct Service {
    label: String,
    plist: PathBuf,
}

fn in_xml(path: &Path) -> String {
    let text = path.to_string_lossy();
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Nothing that belongs to somebody else can be named with this.
fn checked_label(label: &str) -> Result<&str, String> {
    let rest = label.strip_prefix(NAME).and_then(|l| l.strip_prefix('.'));
    let plain = |c: char| c.is_ascii_alphanumeric() || ".-_".contains(c);
    match rest {
        Some(rest) if !rest.is_empty() && rest.chars().all(plain) => Ok(label),
        _ => Err(format!("{LABEL_ENV} must begin with `{NAME}.`: {label}")),
    }
}

impl Service {
    fn find(home: &Home) -> Result<Self, String> {
        let user = user_folder()?;
        let label = match std::env::var(LABEL_ENV) {
            Ok(label) if !label.is_empty() => label,
            // Two folders cannot share one name, and the usual one is for the
            // usual folder.
            _ if usual_home().as_deref() == Some(home.root()) => LABEL.to_owned(),
            _ => {
                return Err(format!(
                    "a scheduler with a folder of its own ({}) needs a name of its own as well: set {LABEL_ENV}, such as {NAME}.second",
                    home.root().display()
                ));
            }
        };
        let label = checked_label(&label)?.to_owned();
        let plist = user
            .join("Library/LaunchAgents")
            .join(format!("{label}.plist"));
        Ok(Service { label, plist })
    }

    fn launchctl(&self, verb: &str) -> io::Result<(bool, String)> {
        let user = format!("gui/{}", sys::user_id());
        let mut command = Command::new("/bin/launchctl");
        match verb {
            "bootstrap" => command.args([verb, &user]).arg(&self.plist),
            _ => command.args([verb, &format!("{user}/{}", self.label)]),
        };
        command.stdin(Stdio::null()).stdout(Stdio::null());
        let mut process = command.stderr(Stdio::piped()).spawn()?;
        let mut ended = None;
        let done = within(LAUNCHD_PATIENCE, || {
            ended = process.try_wait().transpose();
            ended.is_some()
        });
        if !done {
            // It is not ended by force: it may be half-way through.
            return Err(io::Error::other("launchctl does not answer"));
        }
        let succeeded = ended.transpose()?.is_some_and(|status| status.success());
        let mut text = String::new();
        if let Some(mut said) = process.stderr.take() {
            said.read_to_string(&mut text)?;
        }
        Ok((succeeded, text.trim().to_owned()))
    }

    /// The folder of another scheduler, if this name belongs to that.
    fn other_folder(&self, home: &Home) -> Option<PathBuf> {
        let folder = folder_in(&self.plist)?;
        (!is_same(Some(&folder), Some(home.root()))).then_some(folder)
    }

    /// Why another scheduler of this user may need this command, if one does.
    /// `is_ours`: whether our name belongs to us.
    fn needed(&self, is_ours: bool, command: &Path) -> Option<String> {
        let own = self.plist.parent().map(Path::to_owned);
        // `HOME` may lead somewhere else.
        let usual = sys::user_home().map(|home| home.join("Library/LaunchAgents"));
        for folder in own.into_iter().chain(usual) {
            let list = || fs::read_dir(&folder)?.collect::<io::Result<Vec<_>>>();
            let list = match list() {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Some(format!(
                        "another scheduler may need it, because {} cannot be read: {error}",
                        folder.display()
                    ));
                }
                Ok(list) => list,
            };
            for plist in list.iter().map(fs::DirEntry::path) {
                let is_one = name_of(&plist)
                    .and_then(|name| name.strip_suffix(".plist"))
                    .is_some_and(|label| checked_label(label).is_ok());
                if !is_one || is_ours && is_same(Some(&plist), Some(&self.plist)) {
                    continue;
                }
                if folder_in(&plist).is_none_or(|f| command::may_need(&Home::new(f), command)) {
                    return Some(format!("the scheduler of {} may need it", plist.display()));
                }
            }
        }
        None
    }

    /// What launchd reads, and what a `setup` has left that was cut off.
    fn papers(&self) -> Vec<PathBuf> {
        let (Some(folder), Some(name)) = (self.plist.parent(), name_of(&self.plist)) else {
            return Vec::new();
        };
        let is_half = |path: &PathBuf| name_of(path).is_some_and(|half| is_half_of(name, half));
        let halves = items(folder).into_iter().filter(is_half);
        let whole = self.plist.exists().then(|| self.plist.clone());
        whole.into_iter().chain(halves).collect()
    }

    fn is_registered(&self) -> Result<bool, String> {
        match self.launchctl("print") {
            Ok((known, _)) => Ok(known),
            Err(error) => Err(format!(
                "launchd cannot be asked about {}: {error}",
                self.label
            )),
        }
    }

    /// Jobs go on without the scheduler.
    fn unregister(&self) -> Result<(), String> {
        if !self.is_registered()? {
            return Ok(());
        }
        let (_, said) = self.launchctl("bootout").map_err(|e| e.to_string())?;
        if within(Duration::from_secs(30), || {
            self.is_registered() == Ok(false)
        }) {
            Ok(())
        } else {
            Err(format!("launchd does not let go of {}: {said}", self.label))
        }
    }

    fn register(&self) -> Result<(), String> {
        let mut said = String::new();
        // For a moment after an old one has been removed launchd refuses.
        let done = within(Duration::from_secs(10), || {
            match self.launchctl("bootstrap") {
                Ok((true, _)) => return true,
                Ok((false, why)) => said = why,
                Err(error) => said = error.to_string(),
            }
            thread::sleep(Duration::from_millis(400));
            false
        });
        if done {
            Ok(())
        } else {
            Err(format!("launchd refuses {}: {said}", self.plist.display()))
        }
    }

    fn describe(&self, program: &Path, home: &Home) -> String {
        let text = in_xml;
        // `Interactive`: otherwise jobs only get a fraction of the processor
        // while the machine is busy.
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{}</string>
	<key>ProgramArguments</key>
	<array>
		<string>{}</string>
		<string>daemon</string>
		<string>--service</string>
	</array>
	<key>EnvironmentVariables</key>
	<dict>
		<key>{HOME_ENV}</key>
		<string>{}</string>
	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<key>ProcessType</key>
	<string>Interactive</string>
</dict>
</plist>
"#,
            self.label,
            text(program),
            text(home.root())
        )
    }
}

/// The folder of the scheduler that this file of launchd is about.
fn folder_in(plist: &Path) -> Option<PathBuf> {
    let plist = fs::read_to_string(plist).ok()?;
    let (_, rest) = plist.split_once(&format!("<key>{HOME_ENV}</key>"))?;
    let (value, _) = rest.split_once("<string>")?.1.split_once("</string>")?;
    let folder = value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    Some(PathBuf::from(folder))
}

fn user_folder() -> Result<PathBuf, String> {
    let user = std::env::var_os("HOME").filter(|h| !h.is_empty());
    Ok(user.map(PathBuf::from).ok_or("HOME is not set")?)
}

/// Do both lead to the same file?
fn is_same(one: Option<&Path>, other: Option<&Path>) -> bool {
    let real = |path: &Path| fs::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    one.map(real) == other.map(real)
}

/// The folder of whoever is logged in, whatever the environment says.
fn usual_home() -> Option<PathBuf> {
    Some(sys::user_home()?.join(format!(".{NAME}")))
}

fn within(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let begun = Instant::now();
    loop {
        if done() {
            return true;
        }
        if begun.elapsed() > limit {
            return false;
        }
        thread::sleep(Duration::from_millis(20));
    }
}

fn yes(question: &str) -> bool {
    let mut out = io::stdout();
    let _ = write!(out, "{question} [y/N] ").and_then(|()| out.flush());
    let mut answer = String::new();
    let _ = io::stdin().read_line(&mut answer);
    matches!(answer.trim(), "y" | "Y" | "yes")
}

fn can_ask() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Nobody else installs or removes anything as long as this is there. Two at
/// once would each take away what the other has just done.
struct Alone {
    /// Closing it gives the lock back.
    _folder: fs::File,
}

impl Alone {
    /// The lock belongs to a folder that is there anyway, so that nothing of
    /// ours is left behind.
    fn wait() -> Result<Self, String> {
        let text = |error: io::Error| format!("your home folder: {error}");
        let folder = fs::File::open(user_folder()?).map_err(text)?;
        let mut announced = false;
        let mut failed = None;
        let done = within(2 * PATIENCE, || match lock::try_lock(&folder) {
            Ok(true) => true,
            Ok(false) => {
                if !std::mem::replace(&mut announced, true) {
                    out!("waiting for another `{NAME} setup` or `{NAME} uninstall` to end");
                }
                false
            }
            Err(error) => {
                failed = Some(error);
                true
            }
        });
        match failed {
            Some(error) => Err(text(error)),
            None if done => Ok(Alone { _folder: folder }),
            None => Err(format!(
                "another `{NAME} setup` or `{NAME} uninstall` does not end; nothing was changed"
            )),
        }
    }
}

pub fn setup(home: &Home, program: &Path) -> Result<(), String> {
    if !program.is_absolute() || !program.is_file() {
        return Err(format!(
            "where is the program? Not at {}",
            program.display()
        ));
    }
    let service = Service::find(home)?;
    let _alone = Alone::wait()?;
    if let Some(other) = service.other_folder(home) {
        return Err(format!(
            "the name {} belongs to the scheduler with the folder {}; set {LABEL_ENV} to another one",
            service.label,
            other.display()
        ));
    }
    folder::claim(home)?;
    let first = !home.ledger().exists();
    let new = copy_of(program, home)?;
    let before = Before::look(&service, home)?;
    // The scheduler goes on until here, so if this fails nothing has changed.
    // First the program and then what names it, in case we are cut off.
    if let Err(why) = put(new, &service, home) {
        let _ = before.put_back(&service, home);
        return Err(why);
    }
    let machine = start(&service, home)
        .map_err(|why| format!("{why}.\n{}", before.bring_back(&service, home)))?;
    let _ = fs::remove_file(home.program_before());
    out!(
        "the scheduler runs, version {}, and keeps everything in {}",
        machine.version,
        home.root().display()
    );
    for alarm in &machine.alarms {
        out!("warning: {}", alarm.text);
    }
    if let Err(error) = command::remember(home, program, &command::folders()) {
        out!(
            "warning: `{NAME} uninstall` will not remove {}, because it cannot be written down: {error}",
            program.display()
        );
    }
    if first {
        try_one(home)?;
    }
    out!("settings: {}", home.config().display());
    match settings::this_machine(home).and_then(|m| settings::renew_comments(home, &m)) {
        Ok(None) => {}
        Ok(Some(before)) => out!(
            "the comments in that file are those of this version now, and what you have written or changed is as it was; the file from before is {}",
            before.display()
        ),
        Err(error) => out!(
            "warning: the comments in that file are still those of an earlier version, because they cannot be renewed: {error}"
        ),
    }
    Ok(())
}

/// What a write has left that was cut off, see `disk::sibling`. Somebody may keep
/// copies of their own with names that are nearly like that.
fn is_half_of(name: &str, half: &str) -> bool {
    let rest = half
        .strip_prefix(name)
        .and_then(|n| n.strip_prefix(".tmp."));
    let is_number = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    rest.and_then(|rest| rest.split_once('.'))
        .is_some_and(|(process, count)| is_number(process) && is_number(count))
}

/// The new version, not in its place yet, but it has been tried. `None` if it
/// was started from there itself.
fn copy_of(program: &Path, home: &Home) -> Result<Option<Prepared>, String> {
    let own = home.program();
    // Of others that were cut off. Nobody but us does this now.
    for path in items(home.root()) {
        if name_of(&path).is_some_and(|half| is_half_of(NAME, half)) && path != program {
            let _ = fs::remove_file(path);
        }
    }
    if is_same(Some(program), Some(&own)) {
        return Ok(None);
    }
    let copy = Prepared::copy(&own, program).map_err(|e| {
        format!(
            "{} cannot be copied to {}: {e}",
            program.display(),
            own.display()
        )
    })?;
    let done = Command::new(copy.tmp())
        .arg("version")
        .stdin(Stdio::null())
        .output();
    match done {
        Ok(done) if done.status.success() => Ok(Some(copy)),
        Ok(done) => Err(format!(
            "a copy of {} does not run: {}",
            program.display(),
            done.status
        )),
        Err(error) => Err(format!(
            "a copy of {} does not run: {error}",
            program.display()
        )),
    }
}

fn put(new: Option<Prepared>, service: &Service, home: &Home) -> Result<(), String> {
    let own = home.program();
    new.map_or(Ok(()), Prepared::put_in_place)
        .map_err(|error| format!("{}: {error}", own.display()))?;
    let paper = service.describe(&own, home);
    fs::create_dir_all(service.plist.parent().unwrap_or(Path::new("/")))
        .and_then(|()| disk::replace_for_good(&service.plist, paper.as_bytes()))
        .map_err(|error| format!("{}: {error}", service.plist.display()))
}

/// Let the new scheduler take the place of the old one, if there is one.
fn start(service: &Service, home: &Home) -> Result<Box<MachineReply>, String> {
    service.unregister()?;
    let runs = || lock::is_held(&home.scheduler_lock()).unwrap_or(false);
    if !within(Duration::from_secs(20), || !runs()) {
        return Err(
            "another scheduler that launchd does not know runs in this folder; end that one first"
                .into(),
        );
    }
    service.register()?;
    out!("registered with launchd as {}", service.label);
    wait_for_scheduler(home).map_err(|why| {
        let log = home.own_log();
        format!("{why}. What it has said itself is in {}", log.display())
    })
}

/// What was there before `setup`.
struct Before {
    registered: bool,
    plist: Option<Vec<u8>>,
    /// Whether there was one in our folder. Then it has a second name now.
    has_program: bool,
}

impl Before {
    fn look(service: &Service, home: &Home) -> Result<Self, String> {
        let plist = match fs::read(&service.plist) {
            Ok(text) => Some(text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(format!("{}: {error}", service.plist.display())),
        };
        let (own, second) = (home.program(), home.program_before());
        // If it is still there, a `setup` was cut off, and then only the one that
        // was there before is known to work.
        let was_cut_off = second.exists() && !has_proven_itself(home);
        let linked = if was_cut_off {
            Ok(())
        } else {
            gone(fs::remove_file(&second)).and_then(|()| fs::hard_link(&own, &second))
        };
        let has_program = match linked {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(format!("{}: {error}", second.display())),
        };
        Ok(Before {
            // It may have been cut off just when nobody was registered.
            registered: service.is_registered()? || was_cut_off && plist.is_some(),
            plist,
            has_program,
        })
    }

    /// Is this the program that launchd starts?
    fn names(&self, program: &Path) -> bool {
        let line = format!("<string>{}</string>", in_xml(program));
        let plist = self.plist.as_deref().map(String::from_utf8_lossy);
        plist.is_some_and(|text| text.contains(&line))
    }

    fn put_back(&self, service: &Service, home: &Home) -> Result<(), String> {
        let plist = match &self.plist {
            Some(text) => disk::replace_for_good(&service.plist, text),
            None => gone(fs::remove_file(&service.plist)),
        };
        let (own, second) = (home.program(), home.program_before());
        let program = if self.has_program {
            // If both are still the same file this does nothing at all.
            fs::rename(&second, &own).and_then(|()| gone(fs::remove_file(&second)))
        } else {
            gone(fs::remove_file(&own))
        };
        plist
            .map_err(|error| format!("{}: {error}", service.plist.display()))
            .and(program.map_err(|error| format!("{}: {error}", own.display())))
    }

    /// Nothing half-done is left behind. Says what there is now.
    fn bring_back(&self, service: &Service, home: &Home) -> String {
        let stopped = service.unregister();
        // Whatever launchd says or does not say, the files have to be right for
        // the next login.
        let done = self.put_back(service, home).and_then(|()| {
            if self.registered {
                service.register()
            } else {
                stopped
            }
        });
        match done {
            Ok(()) if self.registered && self.has_program && self.names(&home.program()) => format!(
                "The scheduler that was there before is registered again; `{NAME} machine` says whether it runs. Everything in {} is as it was",
                home.root().display()
            ),
            // Of a version that had no copy of its own.
            Ok(()) if self.registered => format!(
                "The scheduler is registered as it was before. If you have replaced its program meanwhile, put the former one back and run `{NAME} setup` again. Everything in {} is as it was",
                home.root().display()
            ),
            Ok(()) if lock::is_held(&home.scheduler_lock()).unwrap_or(false) => {
                "Nothing has changed: that scheduler still runs, and none is registered with launchd"
                    .into()
            }
            Ok(()) => "No scheduler runs, and none is registered with launchd".into(),
            Err(why) => {
                let runs = lock::is_held(&home.scheduler_lock()).unwrap_or(false);
                let now = if runs {
                    "A scheduler still runs"
                } else {
                    "No scheduler runs now"
                };
                format!(
                    "{now}, and bringing back what was there before has failed as well: {why}. Run `{NAME} setup` again"
                )
            }
        }
    }
}

/// Does the scheduler run that is in our folder? One that answers, was started by
/// that name and has begun after the program was put there.
fn has_proven_itself(home: &Home) -> bool {
    let changed = |path| fs::metadata(path).map(|m| (m.ctime(), m.ctime_nsec()));
    let began_later = match (changed(home.socket()), changed(home.program())) {
        (Ok(socket), Ok(program)) => socket > program,
        _ => false,
    };
    let is_own = |pid| is_same(proc::program(pid).as_deref(), Some(&home.program()));
    began_later
        && matches!(client::ask(home, Request::Machine {}, None), Ok(Reply::Machine(m)) if is_own(m.process))
}

fn wait_for_scheduler(home: &Home) -> Result<Box<MachineReply>, String> {
    let mut last = String::new();
    let mut machine = None;
    let begun = Instant::now();
    let mut told = false;
    within(PATIENCE, || {
        if !told && begun.elapsed() > Duration::from_secs(3) {
            told = true;
            let most = PATIENCE.as_secs();
            out!("waiting for the scheduler to answer, for at most {most} seconds");
        }
        match client::ask(home, Request::Machine {}, None) {
            Ok(Reply::Machine(m)) if m.version == VERSION => machine = Some(m),
            Ok(_) => last = "another version of the scheduler answers".into(),
            Err(error) => last = error.message,
        }
        machine.is_some()
    });
    machine.ok_or(format!("the scheduler has not started: {last}"))
}

/// One small job, from the line to its result.
fn try_one(home: &Home) -> Result<(), String> {
    let text = |error: crate::proto::ErrorReply| format!("the first job: {}", error.message);
    let (env, _) = client::environment();
    let submit = Submit {
        command: vec!["/usr/bin/true".into()],
        cwd: "/".into(),
        need_mb: 64,
        stop_mb: None,
        remind_secs: None,
        level: Level::Normal,
        can_stop: true,
        uses_gpu: false,
        shares: Shares::new(),
        kind: None,
        request_id: sys::random_id(),
        submitted_by: "setup".into(),
        env,
        folder_is_gone: false,
    };
    let Reply::Job(job) = client::submit(home, submit, &[]).map_err(text)? else {
        return Err("the first job: no answer".into());
    };
    let limit = Duration::from_secs(60);
    match client::wait(home, job.job, Some(limit), None, || false).map_err(text)? {
        Reply::Job(job) if job.state == State::Succeeded => {
            out!("a first small job has run");
        }
        Reply::Job(job) => out!(
            "warning: a first small job is {}: {}",
            job.state.as_str(),
            job.reason
        ),
        _ => {}
    }
    Ok(())
}

/// The ledger, what belongs to it, and earlier ones that were of no use.
fn is_ledger(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("ledger.") else {
        return false;
    };
    let rest = match rest.strip_prefix("broken-").map(|r| r.split_once('.')) {
        Some(Some((n, rest))) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => rest,
        Some(_) => return false,
        None if ["mark", "damage", "before-upgrade.db"].contains(&rest) => return true,
        None => rest,
    };
    ["db", "db-wal", "db-shm", "db-journal"].contains(&rest)
}

/// What is ours in our folder. Others may have put something there as well.
fn is_ours(name: &str) -> bool {
    let known = [
        "config.toml",
        "config.applied.toml",
        "config.before-upgrade.toml",
        "command.json",
        "spare",
        "spare.tmp",
        "scheduler.lock",
        "logs",
        "jobs",
    ];
    let name = folder::cut_off(name).unwrap_or(name);
    is_litter(name)
        || known.contains(&name)
        || is_ledger(name)
        || name == format!(".{NAME}")
        || name == format!("{NAME}.sock")
        || name == NAME
        || name == format!("{NAME}.before")
}

/// The Finder leaves this wherever somebody has looked.
fn is_litter(name: &str) -> bool {
    folder::kind(name) == Some(Kind::Litter)
}

/// In the folder `logs`: which job is which, once the ledger is gone.
const KEPT: &str = "kept-jobs.jsonl";

/// What we write into the folder `logs`, see [`crate::logbook::rotate`].
fn is_own_log(name: &str) -> bool {
    let ending = match name.split_once('.') {
        Some(("scheduler", rest)) => rest.strip_suffix("log"),
        Some(("signals", rest)) => rest.strip_suffix("jsonl"),
        _ => None,
    };
    let is_number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    is_litter(name)
        || folder::cut_off(name).unwrap_or(name) == KEPT
        || ending.is_some_and(|n| n.is_empty() || n.strip_suffix('.').is_some_and(is_number))
}

fn is_job_folder(path: &Path) -> bool {
    let name = name_of(path).unwrap_or_default();
    let number = name.strip_prefix(GOING).unwrap_or(name);
    let is_number = number.parse().is_ok_and(|n: JobId| number == n.to_string());
    is_number && path.is_dir() && !path.is_symlink()
}

/// What others have put into our folder.
fn strangers(home: &Home) -> Vec<PathBuf> {
    let named = |path: &Path, is_ours: fn(&str) -> bool| name_of(path).is_some_and(is_ours);
    let mut all = items(home.root());
    all.retain(|path| !named(path, is_ours));
    all.extend(
        items(&home.logs())
            .into_iter()
            .filter(|p| !named(p, is_own_log)),
    );
    for path in items(&home.jobs()) {
        if is_job_folder(&path) {
            let is_known = |name: &str| folder::kind(name).is_some();
            all.extend(items(&path).into_iter().filter(|p| !named(p, is_known)));
        } else if !named(&path, is_litter) {
            all.push(path);
        }
    }
    all
}

/// In this order, so that whatever is left if it fails is still of use: the
/// ledger goes after the jobs, the settings after the ledger, and what says
/// that the folder is ours comes last.
fn ours(home: &Home) -> Vec<PathBuf> {
    // It may have been chosen by mistake, and then it is full of other things.
    if !folder::is_ours(home) {
        return Vec::new();
    }
    let mut all: Vec<PathBuf> = items(home.root())
        .into_iter()
        .filter(|path| name_of(path).is_some_and(is_ours))
        .filter(|path| !path.is_dir() || *path == home.jobs() || *path == home.logs())
        .collect();
    let settings = [
        home.config(),
        home.applied_config(),
        home.config_before_upgrade(),
    ];
    all.sort_by_cached_key(|path| {
        let rank = if *path == home.jobs() || *path == home.logs() {
            0
        } else if *path == folder::sign(home) {
            4
        } else if [home.scheduler_lock(), home.program(), home.command()].contains(path) {
            3
        } else if settings.contains(path) {
            2
        } else {
            1
        };
        (rank, path.clone())
    });
    all
}

fn items(folder: &Path) -> Vec<PathBuf> {
    let items = fs::read_dir(folder).into_iter().flatten().flatten();
    let mut all: Vec<PathBuf> = items.map(|item| item.path()).collect();
    all.sort();
    all
}

fn name_of(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()
}

struct Unfinished {
    running: u64,
    waiting: u64,
}

impl Unfinished {
    fn none(&self) -> Result<(), String> {
        let jobs = match self.running + self.waiting {
            0 => return Ok(()),
            1 => "1 job has".to_owned(),
            all => format!("{all} jobs have"),
        };
        Err(format!(
            "{jobs} not finished: {} running, {} waiting. Wait or cancel first; nothing was removed",
            self.running, self.waiting
        ))
    }

    fn count<'a>(totals: impl Iterator<Item = (&'a str, u64)>) -> Self {
        let mut all = Unfinished {
            running: 0,
            waiting: 0,
        };
        for (state, n) in totals {
            match State::parse(state) {
                Some(state) if state.is_finished() => {}
                Some(state) if state.is_waiting() => all.waiting += n,
                _ => all.running += n,
            }
        }
        all
    }
}

/// From the ledger itself. Only while no scheduler runs.
fn unfinished_in_ledger(home: &Home) -> Result<Unfinished, String> {
    let unknown = |error: &dyn std::fmt::Display| {
        format!(
            "it cannot be told whether all jobs have finished: {error}. `{NAME} setup` repairs the ledger; nothing was removed"
        )
    };
    let jobs_exist = folder::holds_jobs(home).map_err(|error| unknown(&error))?;
    if !jobs_exist && !home.ledger().exists() {
        return Ok(Unfinished::count(std::iter::empty()));
    }
    let totals = SqliteStore::open(home, jobs_exist).and_then(|store| store.totals());
    let totals = totals.map_err(|error| unknown(&error))?;
    Ok(Unfinished::count(
        totals.iter().map(|(state, n)| (state.as_str(), *n)),
    ))
}

pub fn uninstall(home: &Home, keep_logs: bool, sure: bool) -> Result<(), String> {
    let service = Service::find(home)?;
    let _alone = Alone::wait()?;
    let other = service.other_folder(home);
    if let Some(other) = &other {
        out!(
            "the name {} belongs to the scheduler with the folder {}, so its registration stays",
            service.label,
            other.display()
        );
    }
    let registered = other.is_none() && service.is_registered()?;
    let all = Request::List {
        state: None,
        limit: Some(1),
    };
    if let Ok(Reply::List(list)) = client::ask(home, all, None) {
        let totals = list.totals.iter().map(|(state, n)| (state.as_str(), *n));
        Unfinished::count(totals).none()?;
    }
    let ours = ours(home);
    let papers = if other.is_none() {
        service.papers()
    } else {
        Vec::new()
    };
    if !registered && papers.is_empty() && ours.is_empty() {
        out!("nothing is installed");
        name_the_program(&[]);
        if !items(home.root()).is_empty() {
            out!(
                "{} belongs to something else, so it stays as it is",
                home.root().display()
            );
        }
        return Ok(());
    }

    let found = if ours.is_empty() {
        // Then the folder is not ours, and neither is what is written there.
        command::Found::default()
    } else {
        command::find(home, |path| service.needed(other.is_none(), path))
    };

    out!("this will be removed:");
    if registered {
        out!("  the registration {} with launchd", service.label);
    }
    let commands = found.ours.iter().map(|command| command.path());
    for path in papers.iter().map(PathBuf::as_path).chain(commands) {
        out!("  {}", path.display());
    }
    let kept = [home.logs(), folder::sign(home)];
    for path in &ours {
        if !keep_logs {
            out!("  {}", path.display());
        } else if *path == home.jobs() {
            out!("  {}, except for the output", path.display());
        } else if !kept.contains(path) {
            out!("  {}", path.display());
        }
    }
    if !keep_logs && !ours.is_empty() {
        out!(
            "  {}, unless something else is in it",
            home.root().display()
        );
    }
    if keep_logs {
        out!(
            "the output of all jobs, a list of them and our own log stay in {}; delete that folder when you do not need them any more",
            home.root().display()
        );
    }
    if !sure {
        if !can_ask() {
            return Err("nothing was removed; add --yes to do it".into());
        }
        if !yes("Go on?") {
            return Err("nothing was removed".into());
        }
    }

    // In case anything goes wrong.
    let paper = match fs::read(&service.plist) {
        Err(error) if !papers.is_empty() && error.kind() != io::ErrorKind::NotFound => {
            return Err(format!("{}: {error}", service.plist.display()));
        }
        paper => paper.ok().filter(|_| !papers.is_empty()),
    };
    // From now on nobody can submit anything.
    if registered {
        service.unregister()?;
    }
    let remove_most = || {
        let held = take_over(home, &ours)?;
        // What launchd reads goes first: if we are cut off, it must not start
        // anything after the next login that is only half there.
        remove_files(&papers)?;
        remove_folder(home, &ours, keep_logs)?;
        Ok(held)
    };
    let held = remove_most().map_err(|why: String| {
        match put_back(&service, paper.as_deref(), registered) {
            Ok(()) => why,
            Err(more) => format!("{why}\nand the scheduler does not run any more: {more}"),
        }
    })?;
    if held.is_some() {
        remove_programs(home, keep_logs, &found.ours).map_err(|why| {
            format!(
                "nearly everything is removed, but not this: {why}. {}",
                how_to_finish(home)
            )
        })?;
    }
    if !ours.is_empty() {
        let strangers = strangers(home);
        for path in &strangers {
            out!("not ours, so it stays: {}", path.display());
        }
        if home.root().exists() && items(home.root()).is_empty() {
            out!("the empty folder stays: {}", home.root().display());
        }
    }
    let mut named: Vec<PathBuf> = found.ours.iter().map(|c| c.path().to_owned()).collect();
    for (path, why) in found.stay {
        out!("this stays, because {why}: {}", path.display());
        named.push(path);
    }
    if found.is_unknown {
        out!("nothing says where the command `{NAME}` was installed, so if there is one, it stays");
    }
    name_the_program(&named);
    // We do not look for them, because their settings are none of our business.
    out!(
        "if you have added {NAME} to the settings of another program yourself, remove that entry there"
    );
    out!("done");
    Ok(())
}

fn remove_files(files: &[PathBuf]) -> Result<(), String> {
    files.iter().try_for_each(|path| {
        gone(fs::remove_file(path)).map_err(|error| format!("{}: {error}", path.display()))
    })
}

/// It has not worked, so the scheduler goes on with whatever is left.
fn put_back(service: &Service, paper: Option<&[u8]>, registered: bool) -> Result<(), String> {
    if let Some(text) = paper
        && !service.plist.exists()
    {
        disk::replace_for_good(&service.plist, text)
            .map_err(|error| format!("{}: {error}", service.plist.display()))?;
    }
    if registered {
        service.register()?;
    }
    Ok(())
}

/// The one that runs right now, unless it has been removed or named already, or
/// belongs to another scheduler.
fn name_the_program(named: &[PathBuf]) {
    if let Ok(program) = std::env::current_exe()
        && program.exists()
        && !named.iter().any(|n| is_same(Some(&program), Some(n)))
        && !command::is_a_copy(&program)
    {
        out!(
            "this program itself stays: {}. If nobody needs it any more, remove it the way it was put there",
            program.display()
        );
    }
}

/// As long as we hold this, no other scheduler can begin. `None`: there is no
/// folder of ours.
fn take_over(home: &Home, ours: &[PathBuf]) -> Result<Option<fs::File>, String> {
    if ours.is_empty() {
        return Ok(None);
    }
    let scheduler = lock::open(&home.scheduler_lock()).map_err(|error| error.to_string())?;
    if !within(Duration::from_secs(10), || {
        lock::try_lock(&scheduler).unwrap_or(false)
    }) {
        return Err("a scheduler still runs in this folder; end that one first".into());
    }
    unfinished_in_ledger(home)?.none()?;
    Ok(Some(scheduler))
}

/// Everything in our folder but what is needed to go on, see `remove_programs`.
/// If anything goes wrong here, launchd needs the program once more.
fn remove_folder(home: &Home, ours: &[PathBuf], keep_logs: bool) -> Result<(), String> {
    if ours.is_empty() {
        return Ok(());
    }
    if keep_logs
        && home.ledger().exists()
        && let Err(error) = name_the_kept(home)
    {
        out!("warning: there will be no list of the jobs, because it cannot be written: {error}");
    }
    let remove = |path: &Path| {
        if path == home.jobs() {
            return remove_jobs(path, keep_logs);
        }
        if path != home.logs() {
            return gone(fs::remove_file(path)).map_err(|e| format!("{}: {e}", path.display()));
        }
        if keep_logs {
            return Ok(());
        }
        empty(path, is_own_log)
    };
    let last = [
        home.program(),
        home.command(),
        home.scheduler_lock(),
        folder::sign(home),
    ];
    let is_last = |path: &Path| last.iter().any(|last| last == path);
    for path in ours.iter().filter(|path| !is_last(path)) {
        remove(path)?;
    }
    // Opening the ledger may have left something next to it.
    for path in items(home.root()) {
        if name_of(&path).is_some_and(is_ledger) {
            remove(&path)?;
        }
    }
    Ok(())
}

/// The command, our own copy, and what says whose they are, in this order. As
/// soon as one of them cannot be removed the others stay, so that it can be
/// tried again.
fn remove_programs(home: &Home, keep_logs: bool, commands: &[command::Ours]) -> Result<(), String> {
    for command in commands {
        let failed = |error| format!("{}: {error}", command.path().display());
        command.remove().map_err(failed)?;
    }
    remove_files(&[home.program(), home.command(), home.scheduler_lock()])?;
    if keep_logs {
        // So that a later `uninstall` knows whose they are.
        return folder::put_sign(home).map_err(|error| error.to_string());
    }
    remove_files(&[folder::sign(home)])?;
    // There may be something in it that is not ours, or it may be a link to a
    // folder on another disk, or lie where nobody may change anything. All that
    // was in it is gone, and that is what counts.
    let _ = fs::remove_dir(home.root());
    Ok(())
}

/// If `remove_programs` has failed. The command may be gone by then.
fn how_to_finish(home: &Home) -> String {
    let program = home.program();
    if program.exists() {
        return format!(
            "Once that is settled, run `{} uninstall`",
            program.display()
        );
    }
    let left = [home.command(), home.scheduler_lock(), folder::sign(home)];
    let left = left.iter().filter(|path| path.exists());
    let left: Vec<String> = left.map(|path| path.display().to_string()).collect();
    format!("Delete by hand what is left: {}", left.join(", "))
}

/// The output is of little use if nobody knows what it is of. One line for each
/// job, added to those of what was kept before.
fn name_the_kept(home: &Home) -> Result<(), String> {
    let jobs = SqliteStore::open(home, true).and_then(|store| store.finished(None, u32::MAX));
    let jobs = jobs.map_err(|error| error.to_string())?;
    let path = home.logs().join(KEPT);
    let before = match fs::read_to_string(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        text => text.map_err(|error| error.to_string())?,
    };
    // It may have been tried before, and something was in the way later on.
    let known: HashSet<&str> = before.lines().collect();
    let new = jobs.iter().rev().map(|entry| {
        let job = &entry.job;
        json!({"job": job.id, "state": job.state.as_str(), "reason": job.reason, "command": job.command,
               "cwd": job.cwd, "submitted_at": job.submitted_at, "ended_at": job.updated_at})
        .to_string()
    });
    let new: Vec<String> = new.filter(|line| !known.contains(line.as_str())).collect();
    if new.is_empty() {
        return Ok(());
    }
    // It goes in a moment anyway, and there may be no other room.
    Spare::new(home).give_up();
    let all = before.lines().chain(new.iter().map(String::as_str));
    let text: String = all.flat_map(|line| [line, "\n"]).collect();
    fs::create_dir_all(home.logs())
        .and_then(|()| disk::replace_for_good(&path, text.as_bytes()))
        .map_err(|error| error.to_string())
}

/// Somebody may have been faster.
fn gone(done: io::Result<()>) -> io::Result<()> {
    match done {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

fn remove_jobs(jobs: &Path, keep_logs: bool) -> Result<(), String> {
    let is_unwanted = |name: &str| match folder::kind(name) {
        Some(Kind::Output) => !keep_logs,
        Some(Kind::Record | Kind::Litter) => true,
        None => false,
    };
    for job in items(jobs).iter().filter(|path| is_job_folder(path)) {
        empty(job, is_unwanted)?;
    }
    empty(jobs, is_litter)
}

/// Take our own files out of a folder. If nothing else is in it, it goes too.
fn empty(folder: &Path, is_ours: impl Fn(&str) -> bool) -> Result<(), String> {
    let text = |path: &Path, error: io::Error| format!("{}: {error}", path.display());
    let list = match fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        list => list.map_err(|error| text(folder, error))?,
    };
    for item in list {
        let item = item.map_err(|error| text(folder, error))?;
        let path = item.path();
        let is_folder = item.file_type().is_ok_and(|kind| kind.is_dir());
        if !is_folder && name_of(&path).is_some_and(&is_ours) {
            gone(fs::remove_file(&path)).map_err(|error| text(&path, error))?;
        }
    }
    if !items(folder).is_empty() {
        // Something of others is in it.
        return Ok(());
    }
    // The link itself, if somebody has put the folder on another disk.
    let done = if folder.is_symlink() {
        fs::remove_file(folder)
    } else {
        fs::remove_dir(folder)
    };
    gone(done).map_err(|error| text(folder, error))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_own_labels_are_ever_named() {
        for fine in [LABEL, &format!("{NAME}.test.1a2b.one")] {
            assert!(checked_label(fine).is_ok(), "{fine}");
        }
        let odd = [
            "com.apple.Finder".to_owned(),
            String::new(),
            NAME.to_owned(),
            format!("{NAME}."),
            format!("{NAME}x.y"),
            format!("{NAME}.a/../com.apple.Finder"),
            format!("{NAME}.a b"),
        ];
        for label in odd {
            assert!(checked_label(&label).is_err(), "{label}");
        }
    }

    #[test]
    fn only_half_a_copy_is_one() {
        assert!(is_half_of(NAME, "smartqueue.tmp.77.0"));
        for other in [
            "smartqueue",
            "smartqueue.new.0.2.0",
            "smartqueue.new.77.0",
            "smartqueue.tmp.0.2.0",
            "smartqueue.tmp.9",
            "smartqueue.tmp.mine",
            "config.toml.tmp.5.0",
        ] {
            assert!(!is_half_of(NAME, other), "{other}");
        }
    }

    #[test]
    fn only_our_own_files_are_removed() {
        for ours in [
            "ledger.db",
            "ledger.db-wal",
            "ledger.broken-1.db",
            "ledger.before-upgrade.db",
            "ledger.before-upgrade.db.new.0",
            "ledger.broken-1.db-wal",
            "ledger.mark",
            "jobs",
            "config.toml.tmp.1.2",
            "config.before-upgrade.toml",
            "config.before-upgrade.toml.tmp.1.2",
            "smartqueue",
            "smartqueue.before",
            "smartqueue.tmp.1.2",
        ] {
            assert!(is_ours(ours), "{ours}");
        }
        for others in [
            "Documents",
            "config.toml.mine",
            "config.toml.tmp.mine",
            "ledger",
            "ledger.xlsx",
            "ledger.broken-1",
            "ledger.broken-old.db",
            "notes.txt",
            "smartqueue-backup",
            ".git",
        ] {
            assert!(!is_ours(others), "{others}");
        }
    }

    #[test]
    fn whatever_the_scheduler_itself_writes_is_known_as_ours() {
        // See `Spare::restore`: 64 MB, and the scheduler may be ended meanwhile.
        let home = Home::new("/x".into());
        let half = home.spare().with_extension("tmp");
        assert!(is_ours(name_of(&half).unwrap()), "{}", half.display());
    }
}
