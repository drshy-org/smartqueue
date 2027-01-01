//! What somebody should know about, for as long as it lasts. Nothing is sent to
//! anybody; it is part of every answer.

use super::{Alarm, Clock, Event, Executor, MemoryReader, NoStart, Processes, Scheduler, Store};
use crate::core::gpu::Allowed;
use crate::core::model::{JobId, Phase};
use crate::core::units::size;

/// That the ledger is not the original one is said for so long.
const REBUILT_SECS: i64 = 86_400;

struct Finding(&'static str, Option<JobId>, String);

impl<E: Executor, P: Processes, S: Store, C: Clock, M: MemoryReader> Scheduler<E, P, S, C, M> {
    pub(super) fn is_disk_low(&self) -> bool {
        self.disk_free_mb
            .is_some_and(|free| free < self.rules.disk_min_mb)
    }

    /// What there is to say right now. Not the same as what was said in the last
    /// round: while there is nothing to do, nobody looks unless somebody asks.
    pub(super) fn alarms_now(&self) -> Vec<Alarm> {
        let wall = self.clock.wall_ms();
        let mut found = self.about_the_machine();
        self.about_jobs(&mut found);
        found
            .into_iter()
            .map(|Finding(kind, job, text)| {
                let known = self.alarms.iter().find(|a| a.kind == kind && a.job == job);
                Alarm {
                    kind: kind.to_owned(),
                    job,
                    text,
                    since: known.map_or(wall, |a| a.since),
                }
            })
            .collect()
    }

    pub(super) fn update_alarms(&mut self) {
        let wall = self.clock.wall_ms();
        self.alarms = self.alarms_now();
        let is_same = |a: &Alarm, b: &Alarm| a.kind == b.kind && a.job == b.job;

        let missing = |all: &[Alarm], from: &[Alarm], kind: &'static str| -> Vec<_> {
            all.iter()
                .filter(|a| !from.iter().any(|b| is_same(a, b)))
                .map(|a| {
                    let text = format!("{}: {}", a.kind, a.text);
                    (a.job, Event { kind, text })
                })
                .collect()
        };
        let mut events = missing(&self.alarms, &self.alarms_saved, "alarm");
        events.extend(missing(&self.alarms_saved, &self.alarms, "alarm_over"));
        if events.is_empty() {
            return;
        }
        match self.store.save_alarms(&self.alarms, &events, wall) {
            Ok(()) => self.alarms_saved.clone_from(&self.alarms),
            Err(error) => self.failed(&error),
        }
    }

    fn about_the_machine(&self) -> Vec<Finding> {
        let mut found = Vec::new();
        let mut say = |kind, text| found.push(Finding(kind, None, text));
        if let Some(trouble) = &self.trouble {
            say("ledger", format!("the ledger cannot be written: {trouble}"));
        }
        let now = super::secs(self.clock.wall_ms());
        if self.crashes.held_since().is_some() {
            say(
                "scheduler_fault",
                "different jobs could not be started, or the scheduler has crashed over them, so the fault is its own; it only tries to start one now and then"
                    .into(),
            );
        }
        if let Some(times) = self.crashes.too_many(now) {
            say(
                "scheduler_crashes",
                format!(
                    "the scheduler has come to an unexpected end {times} times within ten minutes"
                ),
            );
        }
        if let Some(rebuilt) = &self.rebuilt
            && super::secs(rebuilt.at) + REBUILT_SECS > now
        {
            say("ledger_rebuilt", rebuilt.text.clone());
        }
        if let Some(fault) = &self.config_fault {
            say("config", fault.text.clone());
        }
        if self.measured_ms.is_some() && self.last.is_none() {
            say(
                "memory_unreadable",
                "the memory of the machine cannot be read, so nothing starts and nothing is stopped"
                    .into(),
            );
        }
        if self.is_disk_low() {
            say(
                "disk_low",
                format!(
                    "only {} are free on the disk, and {} should be",
                    size(self.disk_free_mb.unwrap_or(0)),
                    size(self.rules.disk_min_mb)
                ),
            );
        }
        let now_ms = self.clock.elapsed_ms();
        let lately = |last: &&NoStart| now_ms.saturating_sub(last.at_ms) < NoStart::LATELY_MS;
        if let Some(last) = self.no_start.as_ref().filter(lately) {
            say(last.alarm, last.why.clone());
        }
        if self.helpless {
            say(
                "nobody_to_stop",
                format!("{}, and no running job may be stopped", self.gauge.why()),
            );
        }
        if self.book.allowed(now, &self.rules) == Allowed::Held {
            say(
                "gpu_held",
                format!(
                    "the machine has restarted unexpectedly while GPU jobs were running, more than once; none starts until somebody runs `{} gpu-resume`",
                    crate::name::NAME
                ),
            );
        }
        if self.gpu_system_mb == Some(None) {
            say(
                "gpu_limit_unknown",
                "macOS does not say how much memory the GPU may use, so only one GPU job runs at a time"
                    .into(),
            );
        }
        let used_mb = self.gpu_used_mb();
        if let Some(limit_mb) = self.gpu_limit_mb().filter(|&most| used_mb > most) {
            say(
                "gpu_over_limit",
                format!(
                    "GPU jobs use {}, and should not use more than {}",
                    size(used_mb),
                    size(limit_mb)
                ),
            );
        }
        if self.book.leaked() {
            say(
                "gpu_leak",
                format!(
                    "the last GPU jobs are over, but more than {} that were locked in memory have not come back; a restart of the machine helps",
                    size(self.rules.gpu_leak_mb)
                ),
            );
        }
        found
    }

    /// Everything that GPU jobs really use at the moment.
    pub(super) fn gpu_used_mb(&self) -> u64 {
        let running = self.live.values();
        let running =
            running.filter(|l| l.entry.job.uses_gpu && l.active().is_some() && !l.is_empty());
        running.map(|l| l.used.mb).sum::<u64>() + self.gpu_left_behind_mb()
    }

    fn about_jobs(&self, found: &mut Vec<Finding>) {
        let now_ms = self.clock.elapsed_ms();
        for (&id, live) in &self.live {
            let job = &live.entry.job;
            let mut say = |kind, text| found.push(Finding(kind, Some(id), text));
            if job.left_behind {
                say(
                    "left_behind",
                    "something that it has started is still running and is not stopped".into(),
                );
            }
            if let Some((why, _)) = &live.fault {
                say("fault", format!("its records contradict each other: {why}"));
            } else if let Some((why, _)) = &live.unmeasurable {
                let text = format!("the memory that it uses cannot be measured: {why}");
                say("fault", text);
            }
            let Some(run) = live.active() else {
                continue;
            };
            if self.is_stuck(live, now_ms) {
                let secs = self.rules.stuck_after_ms / 1_000;
                say(
                    "stuck",
                    format!("it was asked to stop more than {secs} seconds ago and is still there"),
                );
            }
            let unsettled_ms = live.unreadable_ms.or(live.unclear_ms);
            if unsettled_ms.is_some_and(|at| now_ms - at >= self.rules.stuck_after_ms) {
                let what = "it cannot be found out what has become of its run";
                say("unsettled", format!("{what}: {}", live.note));
            }
            if run.phase != Phase::Running {
                continue;
            }
            let ran_ms = now_ms.saturating_sub(run.began_ms);
            if ran_ms >= self.rules.long_run_ms {
                let hours = self.rules.long_run_ms / 3_600_000;
                say(
                    "long_run",
                    format!("it has been running for more than {hours} hours"),
                );
            }
            if let Some(secs) = job.remind_secs.filter(|&s| ran_ms / 1_000 >= s) {
                say(
                    "remind",
                    format!(
                        "it has been running for longer than the {secs} seconds it was submitted with"
                    ),
                );
            }
        }
    }
}
