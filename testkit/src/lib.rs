//! What a test has started, and how that ends again.
//!
//! Only what provably comes from the test is signalled. macOS says who has
//! created a process, and which session it is in, which it can only have got
//! from its parent. Everything else is left alone.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;
use std::process::{Child, Command};
use std::thread;
use std::time::{Duration, Instant};

use smartqueue::mac::proc::{self, Proc};
use smartqueue::mac::signal::{self, Ours, Outcome};
use smartqueue::mac::sys;
use smartqueue::ports::Ident;

/// Everything that a test program starts has this in its environment, with a
/// value that nobody else has, see `bin/tidy.rs`. It proves nothing, because
/// somebody may have copied it.
pub const RUN: &str = "SMARTQUEUE_TEST_RUN";

pub struct Family<'a> {
    ours: Ours,
    /// Those that have ended as well, because their children still name them.
    known: HashSet<u64>,
    /// What their children say about them if macOS names somebody else.
    versions: HashSet<i32>,
    /// Sessions that one of them has begun, and who. As long as somebody is in
    /// it, its number belongs to nobody else.
    sessions: HashMap<i32, u64>,
    is_one: Box<dyn Fn(&Proc) -> bool + 'a>,
}

impl<'a> Family<'a> {
    /// Nobody belongs to it who is not younger than `eldest`. `is_one` names
    /// those that belong to it for another reason, and has to have a proof.
    ///
    /// A shell may have started something and then become the program that
    /// starts the tests. It keeps its number, so whoever has created the tests
    /// need not be young enough.
    pub fn new(eldest: &Ident, is_one: impl Fn(&Proc) -> bool + 'a) -> io::Result<Self> {
        let own = i32::try_from(std::process::id()).map_err(io::Error::other)?;
        Ok(Family {
            ours: Ours {
                boot_id: sys::boot_id()?,
                since: eldest.unique,
                processes: HashSet::new(),
                coalitions: proc::coalition(own).into_iter().collect(),
                came_from: HashMap::new(),
            },
            known: HashSet::new(),
            versions: HashSet::new(),
            sessions: HashMap::new(),
            is_one: Box::new(is_one),
        })
    }

    /// Whatever this one has created belongs to it. `version` is 0 if nobody
    /// knows it.
    #[must_use]
    pub fn children_of(mut self, unique: u64, version: i32) -> Self {
        self.known.insert(unique);
        self.has_version(version);
        self
    }

    fn has_version(&mut self, version: i32) {
        // This is what older systems say about everybody.
        if version != 0 {
            self.versions.insert(version);
        }
    }

    /// It has just begun a session. Afterwards it may end before anybody has
    /// seen it, and so may those that it has started.
    pub fn begins_with(&mut self, leader: &Ident) {
        self.known.insert(leader.unique);
        self.sessions.insert(leader.pid, leader.unique);
    }

    pub fn knows(&self, who: &Ident) -> bool {
        self.known.contains(&who.unique)
    }

    /// Those that are alive, oldest first. An error does not mean that there is
    /// nobody.
    pub fn look(&mut self) -> io::Result<Vec<Ident>> {
        let table = proc::all()?;
        let own = i32::try_from(std::process::id()).ok();
        let numbers: HashMap<_, _> = table
            .iter()
            .map(|p| (p.ident.pid, p.ident.unique))
            .collect();
        let mut living = Vec::new();
        let mut sessions = HashMap::new();
        // Parents come first.
        for one in table {
            let who = &one.ident;
            if Some(who.pid) == own || who.unique <= self.ours.since {
                continue;
            }
            // SAFETY: no pointers.
            let session = unsafe { libc::getsid(who.pid) };
            let begun_by = sessions.get(&session).or(self.sessions.get(&session));
            let begun_by = begun_by.copied().filter(|leader| {
                who.unique > *leader && numbers.get(&session).is_none_or(|now| now == leader)
            });
            let is_known = self.known.contains(&who.unique)
                || self.known.contains(&one.parent)
                || self.versions.contains(&one.parent_version)
                || begun_by.is_some()
                || (self.is_one)(&one);
            if !is_known {
                continue;
            }
            if session == who.pid {
                sessions.insert(session, who.unique);
            } else if let Some(leader) = begun_by {
                sessions.insert(session, leader);
            }
            self.known.insert(who.unique);
            self.has_version(one.version);
            self.ours.processes.insert(who.clone());
            living.push(who.clone());
        }
        self.sessions = sessions;
        Ok(living)
    }

    /// Ends all of them. Returns who is still there after that, and why.
    pub fn end(&mut self, why: &str, log: &Path) -> Vec<String> {
        let limit = Instant::now() + Duration::from_secs(10);
        let mut answers = HashMap::new();
        loop {
            let living = self.look();
            if living.as_ref().is_ok_and(Vec::is_empty) {
                return Vec::new();
            }
            if Instant::now() > limit {
                let describe = |who: &Ident| {
                    let answer = answers.get(who).unwrap_or(&Outcome::Sent);
                    format!("{} ({answer:?})", described(who))
                };
                return living.map_or_else(
                    |error| vec![format!("macOS does not say who is there: {error}")],
                    |living| living.iter().map(describe).collect(),
                );
            }
            for who in living.unwrap_or_default() {
                let answer = signal::send(&self.ours, &who, libc::SIGKILL, why, log);
                answers.insert(who, answer);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

/// Ends a child of this very process with SIGKILL and collects it.
pub fn end_child(mut child: Child, why: &str, log: &Path) {
    let who = i32::try_from(child.id()).ok().and_then(proc::find);
    let who = who.expect("it is alive").ident;
    let ours = Ours {
        boot_id: sys::boot_id().expect("the machine tells its boot id"),
        since: who.unique,
        processes: [who.clone()].into(),
        coalitions: proc::coalition(who.pid).into_iter().collect(),
        came_from: HashMap::new(),
    };
    assert_eq!(
        signal::send(&ours, &who, libc::SIGKILL, why, log),
        Outcome::Sent
    );
    child.wait().expect("it is our child");
}

/// Number and command, for whoever has to find out where it comes from.
pub fn described(who: &Ident) -> String {
    let number = who.pid.to_string();
    let mut ps = Command::new("/bin/ps");
    let output = ps.args(["-o", "command=", "-p", &number]).output();
    let command = output.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
    let command = command.unwrap_or_default();
    format!("{number} {}", command.chars().take(300).collect::<String>())
}
