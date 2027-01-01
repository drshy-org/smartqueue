//! The only place that signals a process. `scripts/check_signals.py` makes sure
//! that it stays the only one.
//!
//! A signal goes out only if everything we know about its target still holds.
//! Whatever cannot be checked counts as wrong. Each attempt is written down,
//! also the ones that were not made, and why.

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::proc::{self, Proc};
use super::{clock::SystemClock, disk, sys};
use crate::ports::{Clock, Ident};

/// Processes that we have started, or that were started by one of those.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ours {
    /// Process numbers and ids mean nothing after a restart of the machine.
    pub boot_id: String,
    /// The unique id of the oldest one. Whatever was there before is not ours.
    pub since: u64,
    pub processes: HashSet<Ident>,
    /// The groups that macOS keeps them in, see [`proc::coalition`]. Whatever
    /// is in another group was not started by us, whatever the list says.
    #[serde(default)]
    pub coalitions: HashSet<u64>,
    /// Why they are on the list: for each unique id, those through whom it came
    /// out of the job, the supervisor first and its creator last. Only for the
    /// record. Nothing for the supervisor, and not there if nobody knows.
    #[serde(default)]
    pub came_from: HashMap<u64, Vec<u64>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// It has ended already.
    Gone,
    Refused(&'static str),
}

/// Send a signal to one of our own processes.
///
/// The number 0 and negative numbers, which mean whole groups, are refused.
/// The kernel compares the version of the process while it delivers the
/// signal, so the target cannot be swapped between the check and the signal.
pub fn send(ours: &Ours, who: &Ident, signal: i32, why: &str, log: &Path) -> Outcome {
    let mut outcome = Outcome::Refused("never tried");
    let parent = if who.pid > 1 {
        proc::find(who.pid).map(|p| p.parent)
    } else {
        None
    };
    // Loading another program changes the version. Then check everything again.
    for _ in 0..5 {
        outcome = match check(
            ours,
            who,
            sys::boot_id().ok().as_deref(),
            proc::find,
            owner_is_us,
            proc::coalition,
        ) {
            Ok(target) => match deliver(&target, signal) {
                Err(libc::ESRCH) => continue,
                Err(_) => Outcome::Refused("macOS did not allow it"),
                Ok(()) => Outcome::Sent,
            },
            Err(outcome) => outcome,
        };
        break;
    }
    if outcome == Outcome::Refused("never tried") {
        outcome = Outcome::Refused("it kept changing");
    }
    let came_from = ours.came_from.get(&who.unique).map(Vec::as_slice);
    write_down(who, parent, came_from, signal, why, outcome, log);
    outcome
}

fn check(
    ours: &Ours,
    who: &Ident,
    boot_id: Option<&str>,
    find: impl Fn(i32) -> Option<Proc>,
    owner_is_us: impl Fn(i32) -> Option<bool>,
    coalition: impl Fn(i32) -> Option<u64>,
) -> Result<Proc, Outcome> {
    let refuse = |why| Err(Outcome::Refused(why));
    if who.pid <= 1 {
        return refuse("not the number of an ordinary process");
    }
    if who.pid == std::process::id() as i32 {
        return refuse("that is this program itself");
    }
    if boot_id != Some(ours.boot_id.as_str()) {
        return refuse("the list is from before a restart of the machine");
    }
    if !ours.processes.contains(who) {
        return refuse("not on our list");
    }
    if who.unique < ours.since {
        return refuse("it was there before we started anything");
    }
    let Some(now) = find(who.pid) else {
        return Err(Outcome::Gone);
    };
    if now.ident != *who {
        return refuse("another process has this number now");
    }
    match coalition(who.pid) {
        Some(group) if ours.coalitions.contains(&group) => {}
        Some(_) => return refuse("macOS says that something else started it"),
        None => return refuse("macOS does not say what started it"),
    }
    match owner_is_us(who.pid) {
        Some(true) => Ok(now),
        Some(false) => refuse("it belongs to another user"),
        None => refuse("its owner cannot be read"),
    }
}

fn owner_is_us(pid: i32) -> Option<bool> {
    // SAFETY: the kernel writes at most the given number of bytes.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = size_of::<libc::proc_bsdinfo>() as i32;
        let got = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size);
        let us = libc::getuid();
        (got == size).then_some(info.pbi_uid == us && info.pbi_ruid == us)
    }
}

/// `audit_token_t`. The kernel looks at the process number and the version.
#[repr(C)]
struct Token([u32; 8]);

unsafe extern "C" {
    /// From `<libproc.h>`. Returns an error number.
    fn proc_signal_with_audittoken(token: *mut Token, signal: i32) -> i32;
}

fn deliver(target: &Proc, signal: i32) -> Result<(), i32> {
    let mut token = Token([0; 8]);
    token.0[5] = target.ident.pid.cast_unsigned();
    token.0[7] = target.version.cast_unsigned();
    // SAFETY: a valid token that is only read.
    match unsafe { proc_signal_with_audittoken(&raw mut token, signal) } {
        0 => Ok(()),
        -1 => Err(io::Error::last_os_error().raw_os_error().unwrap_or(-1)),
        error => Err(error),
    }
}

fn write_down(
    who: &Ident,
    parent: Option<u64>,
    came_from: Option<&[u64]>,
    signal: i32,
    why: &str,
    outcome: Outcome,
    log: &Path,
) {
    #[derive(Serialize)]
    struct Line<'a> {
        at: i64,
        by: u32,
        why: &'a str,
        signal: i32,
        pid: i32,
        unique: u64,
        /// Who created it, so that the record can be checked afterwards. Once
        /// that one has ended, macOS may name launchd instead.
        parent: Option<u64>,
        /// See [`Ours::came_from`].
        came_from: Option<&'a [u64]>,
        name: String,
        sent: bool,
        not_sent_because: Option<&'a str>,
    }
    let line = Line {
        at: SystemClock.wall_ms(),
        by: std::process::id(),
        why,
        signal,
        pid: who.pid,
        unique: who.unique,
        parent,
        came_from,
        name: if who.pid > 0 {
            proc::name(who.pid)
        } else {
            String::new()
        },
        sent: outcome == Outcome::Sent,
        not_sent_because: match outcome {
            Outcome::Sent => None,
            Outcome::Gone => Some("it has ended already"),
            Outcome::Refused(why) => Some(why),
        },
    };
    // Stopping must work even when the disk is full, so this may fail.
    if let Ok(line) = serde_json::to_vec(&line) {
        let _ = disk::append_line(log, line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TempDir;
    use std::process::{Child, Command};

    fn stranger() -> (Child, Ident) {
        let child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let ident = proc::find(child.id() as i32).unwrap().ident;
        (child, ident)
    }

    fn list(processes: &[&Ident]) -> Ours {
        Ours {
            boot_id: sys::boot_id().unwrap(),
            since: 0,
            processes: processes.iter().map(|&i| i.clone()).collect(),
            coalitions: proc::coalition(std::process::id() as i32)
                .into_iter()
                .collect(),
            came_from: HashMap::new(),
        }
    }

    #[test]
    fn a_hundred_wrong_targets_and_not_one_signal() {
        let dir = TempDir::new("signal");
        let log = dir.path().join("signals");
        let (mut other, real) = stranger();
        let (mut mine, ours) = stranger();
        let attempts = std::cell::Cell::new(0);
        let refused = |list: &Ours, who: &Ident, because: &'static str| {
            for signal in [libc::SIGTERM, libc::SIGKILL] {
                assert_eq!(
                    send(list, who, signal, "test", &log),
                    Outcome::Refused(because)
                );
                attempts.set(attempts.get() + 1);
            }
        };
        for i in 1..=10 {
            // Our list says a number that belongs to someone else by now.
            let reused = Ident {
                unique: real.unique - i,
                ..real.clone()
            };
            refused(
                &list(&[&reused]),
                &reused,
                "another process has this number now",
            );
            let wrong = Ident {
                unique: real.unique + i,
                ..real.clone()
            };
            refused(
                &list(&[&wrong]),
                &wrong,
                "another process has this number now",
            );
            // A real process, correctly named, that is not on the list.
            refused(&list(&[&ours]), &real, "not on our list");
            refused(&list(&[]), &real, "not on our list");
            // The list survived a restart of the machine.
            let old = Ours {
                boot_id: format!("boot-{i}"),
                ..list(&[&real])
            };
            refused(
                &old,
                &real,
                "the list is from before a restart of the machine",
            );
        }
        assert_eq!(attempts.get(), 100);
        for pid in [0, 1, -1, -real.pid, i32::MIN] {
            let who = Ident {
                pid,
                unique: real.unique,
            };
            let ordinary = "not the number of an ordinary process";
            refused(&list(&[&who]), &who, ordinary);
        }
        let own = proc::find(std::process::id() as i32).unwrap().ident;
        refused(&list(&[&own]), &own, "that is this program itself");
        for coalitions in [HashSet::new(), HashSet::from([1])] {
            let elsewhere = Ours {
                coalitions,
                ..list(&[&real])
            };
            let because = "macOS says that something else started it";
            refused(&elsewhere, &real, because);
        }
        assert!(
            other.try_wait().unwrap().is_none(),
            "the stranger is untouched"
        );
        assert!(mine.try_wait().unwrap().is_none());

        for (child, ident) in [(&mut other, &real), (&mut mine, &ours)] {
            assert_eq!(
                send(&list(&[ident]), ident, libc::SIGKILL, "test", &log),
                Outcome::Sent
            );
            child.wait().unwrap();
            assert_eq!(
                send(&list(&[ident]), ident, libc::SIGKILL, "test", &log),
                Outcome::Gone
            );
        }
        let log = std::fs::read_to_string(&log).unwrap();
        assert_eq!(
            log.lines().count(),
            attempts.get() + 4,
            "every attempt is written down"
        );
        assert_eq!(log.matches("\"sent\":true").count(), 2);
    }

    #[test]
    fn what_cannot_be_checked_is_refused() {
        let who = Ident {
            pid: 4242,
            unique: 7,
        };
        let ours = Ours {
            boot_id: "now".into(),
            since: 7,
            processes: [who.clone()].into(),
            coalitions: [9].into(),
            came_from: HashMap::new(),
        };
        let nine = |_| Some(9);
        let same = |_| {
            Some(Proc {
                ident: who.clone(),
                parent: 1,
                version: 1,
                parent_version: 1,
            })
        };
        let refused = |result: Result<Proc, Outcome>| matches!(result, Err(Outcome::Refused(_)));
        let (now, yes) = (Some("now"), |_| Some(true));
        assert!(check(&ours, &who, now, same, yes, nine).is_ok());
        assert!(refused(check(&ours, &who, None, same, yes, nine)));
        let later = Ours {
            since: 8,
            ..ours.clone()
        };
        assert!(refused(check(&later, &who, now, same, yes, nine)));
        assert!(refused(check(
            &ours,
            &who,
            now,
            same,
            |_| Some(false),
            nine
        )));
        assert!(refused(check(&ours, &who, now, same, |_| None, nine)));
        assert!(refused(check(&ours, &who, now, same, yes, |_| Some(8))));
        assert!(refused(check(&ours, &who, now, same, yes, |_| None)));
        assert_eq!(
            check(&ours, &who, now, |_| None, yes, nine),
            Err(Outcome::Gone)
        );
    }

    #[test]
    fn a_process_of_another_user_is_recognised() {
        // launchd belongs to root and is only looked at here.
        assert_ne!(owner_is_us(1), Some(true));
        assert_eq!(owner_is_us(std::process::id() as i32), Some(true));
    }

    #[test]
    fn the_kernel_itself_refuses_a_process_that_was_swapped() {
        let (mut other, real) = stranger();
        let now = proc::find(real.pid).unwrap();
        for wrong in [now.version + 1, now.version - 1, 0] {
            let swapped = Proc {
                version: wrong,
                ..now.clone()
            };
            assert_eq!(deliver(&swapped, libc::SIGKILL), Err(libc::ESRCH));
        }
        assert!(other.try_wait().unwrap().is_none());
        crate::testing::end(&mut other);
    }
}
