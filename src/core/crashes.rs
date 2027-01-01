//! What to do if the scheduler itself keeps crashing, or cannot bring anything
//! to life any more.
//!
//! If it does not survive the start of a job, that counts as a failed start of
//! that job, so one odd job cannot bring it down for ever. But if the next job
//! brings it down as well, the fault is its own. Then no job is blamed, and
//! only one is tried now and then until one has started properly. The same if
//! it survives, but the supervisor of one job after the other ends without a
//! trace.

use serde::{Deserialize, Serialize};

use super::model::JobId;

const LATELY_SECS: i64 = 600;
const MANY: usize = 3;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crashes {
    /// When it had to be started again although nobody had ended it, by the
    /// calendar.
    restarts: Vec<i64>,
    /// The jobs that were about to start when it crashed the last time, with
    /// none that has started properly since.
    suspects: Vec<JobId>,
    /// The same before that. One crash can catch several of them.
    before: Vec<JobId>,
    /// The fault is not that of a job, and this is the last time that it showed
    /// or that a start was tried.
    held: Option<Held>,
    /// The supervisor of this job has ended without a trace, and none has
    /// started properly since.
    #[serde(default)]
    vanished: Option<JobId>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Held {
    since: i64,
    tried: i64,
    /// These have had their turn since. If it is the fault of some jobs after
    /// all, it must not be always the same one that is tried.
    #[serde(default)]
    jobs: Vec<JobId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trust {
    Full,
    /// One start, to see whether it works again.
    One,
    None {
        until: i64,
    },
}

impl Crashes {
    pub fn on_start(&mut self, unexpected: bool, now: i64) {
        self.mind_the_clock(now);
        self.restarts.retain(|at| now < at + LATELY_SECS);
        if unexpected {
            self.restarts.push(now);
            if !self.suspects.is_empty() {
                self.before = std::mem::take(&mut self.suspects);
            }
        }
    }

    /// A time in the future means that the calendar has been set back.
    fn mind_the_clock(&mut self, now: i64) {
        for at in &mut self.restarts {
            *at = (*at).min(now);
        }
        if let Some(held) = &mut self.held {
            held.since = held.since.min(now);
            held.tried = held.tried.min(now);
        }
    }

    /// The scheduler had crashed before the supervisor of this job came to
    /// life. Returns whether that is held against the job.
    pub fn start_was_cut_off(&mut self, job: JobId, now: i64) -> bool {
        if self.held.is_some() {
            return false;
        }
        if !self.before.is_empty() && !self.before.contains(&job) {
            self.hold(job, now);
            return false;
        }
        self.suspects.push(job);
        true
    }

    /// The supervisor of this job has ended before it has left any trace, and
    /// nobody knows why. Returns whether that is held against the job.
    pub fn start_left_no_trace(&mut self, job: JobId, now: i64) -> bool {
        if self.held.is_some() {
            return false;
        }
        if self.vanished.is_some_and(|other| other != job) {
            self.hold(job, now);
            return false;
        }
        self.vanished = Some(job);
        true
    }

    fn hold(&mut self, job: JobId, now: i64) {
        self.held = Some(Held {
            since: now,
            tried: now,
            jobs: vec![job],
        });
    }

    /// Whether a proper start would change anything.
    pub fn is_in_doubt(&self) -> bool {
        !self.suspects.is_empty()
            || !self.before.is_empty()
            || self.held.is_some()
            || self.vanished.is_some()
    }

    /// A job has started properly. Returns whether that changes anything.
    pub fn start_worked(&mut self) -> bool {
        let news = self.is_in_doubt();
        self.suspects.clear();
        self.before.clear();
        (self.held, self.vanished) = (None, None);
        news
    }

    pub fn trust(&self, now: i64, pause_secs: i64) -> Trust {
        match &self.held {
            None => Trust::Full,
            Some(held) if now >= held.tried + pause_secs || now < held.tried => Trust::One,
            Some(held) => Trust::None {
                until: held.tried + pause_secs,
            },
        }
    }

    /// Write this down before the one start that [`Trust::One`] allows.
    pub fn trying(&mut self, job: JobId, now: i64) {
        if let Some(held) = &mut self.held {
            held.tried = now;
            if held.jobs.contains(&job) {
                // Everybody has had a turn, so it goes round once more.
                held.jobs.clear();
            }
            held.jobs.push(job);
        }
    }

    /// Whether this one has been tried since the fault showed. Then others come
    /// first.
    pub fn has_had_its_turn(&self, job: JobId) -> bool {
        self.held.as_ref().is_some_and(|h| h.jobs.contains(&job))
    }

    pub fn held_since(&self) -> Option<i64> {
        self.held.as_ref().map(|h| h.since)
    }

    /// So many unexpected starts lately that somebody should know.
    pub fn too_many(&self, now: i64) -> Option<usize> {
        let lately = self.restarts.iter().filter(|&&at| now < at + LATELY_SECS);
        Some(lately.count()).filter(|&n| n >= MANY)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_odd_job_is_blamed_and_two_are_not() {
        let mut crashes = Crashes::default();
        for now in 0..3 {
            crashes.on_start(true, now);
            assert!(crashes.start_was_cut_off(7, now));
            assert_eq!(crashes.trust(now, 600), Trust::Full);
        }
        // The next one brings it down as well: it was not number 7 after all.
        crashes.on_start(true, 10);
        assert!(!crashes.start_was_cut_off(8, 10));
        assert_eq!(crashes.held_since(), Some(10));
        assert_eq!(crashes.trust(609, 600), Trust::None { until: 610 });
        assert_eq!(crashes.trust(610, 600), Trust::One);
        crashes.trying(8, 610);
        assert_eq!(crashes.trust(611, 600), Trust::None { until: 1_210 });
        assert!(!crashes.start_was_cut_off(9, 612), "nobody is blamed now");
        assert_eq!(crashes.held_since(), Some(10));
        crashes.trying(8, 1_210);
        assert!(crashes.start_worked());
        assert_eq!(crashes.trust(1_211, 600), Trust::Full);
        assert!(!crashes.start_worked());
    }

    #[test]
    fn supervisors_that_vanish_are_the_fault_of_one_job_at_most() {
        let mut crashes = Crashes::default();
        assert!(crashes.start_left_no_trace(7, 1));
        assert!(crashes.start_left_no_trace(7, 2));
        assert!(crashes.is_in_doubt());
        assert!(!crashes.start_left_no_trace(8, 3), "another one as well");
        assert_eq!(crashes.held_since(), Some(3));
        assert!(!crashes.start_left_no_trace(7, 4));
        assert!(crashes.start_worked());
        assert!(crashes.start_left_no_trace(8, 5));
    }

    #[test]
    fn while_nobody_is_blamed_everybody_has_a_turn() {
        let mut crashes = Crashes::default();
        crashes.start_left_no_trace(1, 0);
        crashes.start_left_no_trace(2, 0);
        let turns = |c: &Crashes| [1, 2, 3].map(|job| c.has_had_its_turn(job));
        assert_eq!(turns(&crashes), [false, true, false]);
        crashes.trying(1, 1);
        crashes.trying(3, 2);
        assert_eq!(turns(&crashes), [true, true, true]);
        crashes.trying(2, 3);
        assert_eq!(turns(&crashes), [false, true, false]);
    }

    #[test]
    fn a_proper_start_in_between_clears_the_suspicion() {
        let mut crashes = Crashes::default();
        assert!(crashes.start_was_cut_off(1, 0));
        crashes.on_start(true, 1);
        assert!(crashes.start_worked());
        crashes.on_start(true, 2);
        assert!(crashes.start_was_cut_off(2, 2));
        assert_eq!(crashes.held_since(), None);
    }

    #[test]
    fn one_crash_may_catch_several_jobs() {
        let mut crashes = Crashes::default();
        crashes.on_start(true, 0);
        assert!(
            [1, 2, 3]
                .iter()
                .all(|&job| crashes.start_was_cut_off(job, 0))
        );
        // A crash without any start in between says nothing about them.
        crashes.on_start(true, 1);
        crashes.on_start(true, 2);
        assert!(crashes.start_was_cut_off(2, 2));
        crashes.on_start(true, 3);
        assert!(
            !crashes.start_was_cut_off(1, 3),
            "it was number 2 last time"
        );
        assert_eq!(crashes.held_since(), Some(3));
    }

    #[test]
    fn three_restarts_in_ten_minutes_are_too_many() {
        let mut crashes = Crashes::default();
        crashes.on_start(false, 0);
        crashes.on_start(true, 100);
        crashes.on_start(true, 500);
        assert_eq!(crashes.too_many(500), None);
        crashes.on_start(true, 699);
        assert_eq!(crashes.too_many(699), Some(3));
        assert_eq!(crashes.too_many(700), None, "the first was long ago");
        crashes.on_start(true, 800);
        assert_eq!(crashes.too_many(800), Some(3));
    }

    #[test]
    fn setting_the_calendar_back_does_not_hold_anything_for_ever() {
        let mut crashes = Crashes::default();
        crashes.start_was_cut_off(1, 1_000_000);
        crashes.on_start(true, 1_000_000);
        crashes.start_was_cut_off(2, 1_000_000);
        assert_eq!(crashes.trust(500, 600), Trust::One);
        crashes.on_start(true, 500);
        assert_eq!(crashes.trust(500, 600), Trust::None { until: 1_100 });
    }
}
