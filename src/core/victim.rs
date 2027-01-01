//! Which job to stop when memory runs out, and when to stop the next one.
//! Only jobs that may be stopped are ever handed in here.

use super::model::{JobId, Level};
use super::pressure::{Danger, Gauge};
use super::rules::Rules;

/// A running job that may be stopped to save the others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: JobId,
    pub level: Level,
    /// What it asked for when this run began, not what we made of it since.
    pub asked_mb: u64,
    pub used_mb: u64,
    pub memory_stops: u32,
    pub started_ms: u64,
}

impl Candidate {
    fn over_mb(&self, rules: &Rules) -> u64 {
        let most = self.asked_mb + self.asked_mb * rules.over_request_percent / 100;
        if self.used_mb >= most {
            self.used_mb - self.asked_mb
        } else {
            0
        }
    }
}

/// The lowest level first. Among equals whoever takes much more than it asked
/// for, so that an honest job does not pay for the mistake of another; then
/// whoever has been stopped the fewest times; then the last one to start.
pub fn pick(candidates: &[Candidate], rules: &Rules) -> Option<JobId> {
    use std::cmp::Reverse;
    candidates
        .iter()
        .min_by_key(|c| {
            (
                Reverse(c.level),
                Reverse(c.over_mb(rules)),
                c.memory_stops,
                Reverse(c.started_ms),
                Reverse(c.id),
            )
        })
        .map(|c| c.id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stopping {
    pub id: JobId,
    /// Since it was asked to stop.
    pub for_ms: u64,
    /// After this it is killed. `None`: it is only asked.
    pub grace_secs: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    Nothing,
    Stop {
        id: JobId,
        grace_secs: u32,
    },
    /// It is stopping already, but there is no time left to wait.
    Hurry {
        id: JobId,
        grace_secs: u32,
    },
}

/// One at a time: after each stop, see what it has brought.
#[derive(Clone, Debug, Default)]
pub struct Stopper {
    waiting_for: Vec<JobId>,
    not_before_ms: u64,
}

impl Stopper {
    /// Whether somebody is on the way out, and that is worth waiting for.
    pub fn is_waiting(&self) -> bool {
        !self.waiting_for.is_empty()
    }

    pub fn next(
        &mut self,
        now_ms: u64,
        gauge: &mut Gauge,
        stopping: &[Stopping],
        candidates: &[Candidate],
        rules: &Rules,
    ) -> Act {
        let danger = gauge.danger();
        let critical = danger == Some(Danger::Critical);
        let patience = if critical {
            rules.stuck_after_critical_ms
        } else {
            rules.stuck_after_ms
        };
        // What was read before the stop says nothing about after it. And if one
        // is gone, its memory takes a moment to come back, even if we still
        // wait for another.
        let still_there = |id: &JobId| stopping.iter().any(|s| s.id == *id);
        if !self.waiting_for.iter().all(still_there) {
            self.not_before_ms = now_ms + rules.settle_ms;
        }
        // Whoever has not gone by then is not worth waiting for.
        let hopeful: Vec<_> = stopping.iter().filter(|s| s.for_ms < patience).collect();
        if !hopeful.is_empty() {
            self.waiting_for = hopeful.iter().map(|s| s.id).collect();
            let grace_secs = rules.stop_grace_critical_secs;
            let slow = hopeful
                .iter()
                .find(|s| critical && s.grace_secs.is_some_and(|g| g > grace_secs));
            return slow.map_or(Act::Nothing, |s| Act::Hurry {
                id: s.id,
                grace_secs,
            });
        }
        if !self.waiting_for.is_empty() {
            self.waiting_for.clear();
            self.not_before_ms = self.not_before_ms.max(now_ms);
            gauge.count_from(self.not_before_ms);
        }
        let grace_secs = match gauge.danger() {
            Some(Danger::Critical) => rules.stop_grace_critical_secs,
            Some(Danger::Red) if now_ms >= self.not_before_ms => rules.stop_grace_secs,
            _ => return Act::Nothing,
        };
        match pick(candidates, rules) {
            Some(id) => {
                self.waiting_for = vec![id];
                Act::Stop { id, grace_secs }
            }
            None => Act::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::pressure::Reading;
    use super::*;

    fn rules() -> Rules {
        Rules::for_machine(65_536, 1_000_000)
    }

    fn job(id: JobId) -> Candidate {
        Candidate {
            id,
            level: Level::Normal,
            asked_mb: 1_000,
            used_mb: 1_000,
            memory_stops: 0,
            started_ms: 10,
        }
    }

    #[test]
    fn one_reason_after_the_other() {
        let r = rules();
        assert_eq!(pick(&[], &r), None);
        // Each beats all that follow.
        let low = Candidate {
            level: Level::Low,
            memory_stops: 2,
            started_ms: 0,
            ..job(1)
        };
        let far_over = Candidate {
            used_mb: 3_000,
            memory_stops: 2,
            started_ms: 0,
            ..job(2)
        };
        let over = Candidate {
            used_mb: 1_250,
            memory_stops: 2,
            started_ms: 0,
            ..job(3)
        };
        let latest = Candidate {
            used_mb: 1_249,
            started_ms: 30,
            ..job(4)
        };
        let late = Candidate {
            started_ms: 20,
            ..job(5)
        };
        let stopped_before = Candidate {
            memory_stops: 1,
            started_ms: 40,
            ..job(6)
        };
        let high = Candidate {
            level: Level::High,
            used_mb: 50_000,
            ..job(7)
        };
        let mut all = vec![high, stopped_before, late, latest, over, far_over, low];
        let mut order = Vec::new();
        while let Some(id) = pick(&all, &r) {
            order.push(id);
            all.retain(|c| c.id != id);
        }
        assert_eq!(order, [1, 2, 3, 4, 5, 6, 7]);
    }

    struct Scene {
        gauge: Gauge,
        stopper: Stopper,
        now: Reading,
        stopping: Option<Stopping>,
    }

    impl Scene {
        fn new() -> Self {
            Scene {
                gauge: Gauge::default(),
                stopper: Stopper::default(),
                now: Reading {
                    at_ms: 1_000_000,
                    available_mb: 30_000,
                    pressure: 1,
                    pages_back: 0,
                    swap_mb: 0,
                },
                stopping: None,
            }
        }

        fn second(&mut self, available: u64, pressure: u64) -> Act {
            self.now.at_ms += 1_000;
            self.now.available_mb = available;
            self.now.pressure = pressure;
            self.gauge.read(Some(self.now), &rules());
            if let Some(s) = &mut self.stopping {
                s.for_ms += 1_000;
            }
            let candidates: Vec<_> = [job(1), job(2)]
                .into_iter()
                .filter(|c| self.stopping.is_none_or(|s| s.id != c.id))
                .collect();
            let stopping: Vec<_> = self.stopping.into_iter().collect();
            let act = self.stopper.next(
                self.now.at_ms,
                &mut self.gauge,
                &stopping,
                &candidates,
                &rules(),
            );
            if let Act::Stop { id, grace_secs } | Act::Hurry { id, grace_secs } = act {
                self.stopping = Some(Stopping {
                    id,
                    for_ms: self.stopping.map_or(0, |s| s.for_ms),
                    grace_secs: Some(grace_secs),
                });
            }
            act
        }

        /// Seconds until something is done.
        fn until_act(&mut self, available: u64, pressure: u64) -> (u32, Act) {
            for n in 1..200 {
                let act = self.second(available, pressure);
                if act != Act::Nothing {
                    return (n, act);
                }
            }
            panic!("nothing happened")
        }
    }

    #[test]
    fn red_stops_one_and_then_measures_again() {
        let mut s = Scene::new();
        let stop = |id, grace_secs| Act::Stop { id, grace_secs };
        assert_eq!(s.until_act(9_000, 2), (5, stop(2, 10)));
        for _ in 0..8 {
            assert_eq!(s.second(9_000, 2), Act::Nothing);
        }
        s.stopping = None; // It is gone, but that was not enough.
        // Ten seconds for its memory to come back, then five red readings.
        assert_eq!(s.until_act(9_000, 2), (15, stop(2, 10)));
        s.stopping = None;
        for _ in 0..100 {
            assert_eq!(s.second(30_000, 1), Act::Nothing);
        }
    }

    #[test]
    fn whoever_does_not_go_is_not_waited_for_forever() {
        let mut s = Scene::new();
        assert_eq!(s.until_act(9_000, 2).0, 5);
        let (seconds, act) = s.until_act(9_000, 2);
        assert_eq!(
            act,
            Act::Stop {
                id: 1,
                grace_secs: 10
            }
        );
        // It is measured again from the sixtieth second on.
        assert_eq!(seconds, 60 + 5);
    }

    #[test]
    fn critical_does_not_wait() {
        let mut s = Scene::new();
        let stop = |id| Act::Stop { id, grace_secs: 3 };
        assert_eq!(s.until_act(30_000, 4), (1, stop(2)));
        assert_eq!(s.second(30_000, 4), Act::Nothing);
        s.stopping = None;
        assert_eq!(s.second(30_000, 4), stop(2), "the next one at once");
        assert_eq!(s.until_act(30_000, 4), (10, stop(1)));
    }

    #[test]
    fn a_stop_that_has_begun_is_hurried_once() {
        let mut s = Scene::new();
        assert_eq!(s.until_act(9_000, 2).0, 5);
        let hurry = Act::Hurry {
            id: 2,
            grace_secs: 3,
        };
        assert_eq!(s.second(9_000, 4), hurry);
        assert_eq!(s.second(9_000, 4), Act::Nothing);
        // One that is only asked to end is not asked twice.
        let mut s = Scene::new();
        s.stopping = Some(Stopping {
            id: 2,
            for_ms: 0,
            grace_secs: None,
        });
        assert_eq!(s.second(9_000, 4), Act::Nothing);
    }
}
