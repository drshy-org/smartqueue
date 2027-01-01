//! Once a second: how much memory is left, who uses it, and does a job have to
//! stop?

use std::panic::{AssertUnwindSafe, catch_unwind};

use super::{
    Attempt, Clock, Event, Executor, FAULT_PAUSE_MS, Live, Memory, MemoryReader, Phase, Processes,
    Scheduler, StopWhy, Store, own_fault,
};
use crate::core::model::JobId;
use crate::core::pressure::{Danger, Reading};
use crate::core::state;
use crate::core::units::size;
use crate::core::victim::{Act, Candidate, Stopping};

pub(super) const MB: u64 = 1 << 20;
const MINUTE_MS: u64 = 60_000;
/// If the last look is longer ago, the machine was probably asleep, and nobody
/// has computed anything.
const LONGEST_STEP_MS: u64 = 5_000;
/// Writing down how much memory they use must not keep us from looking at it.
const LONGEST_WRITE_MS: u64 = 500;
/// So many of them make up what is set aside for a run.
const BIG_STEPS: u64 = 10;

impl Live {
    /// The command of the run is really working: not starting, not stopping,
    /// not over.
    fn is_working(&self) -> bool {
        self.main_ended_ms.is_none()
            && !self.is_empty()
            && self
                .active()
                .is_some_and(|a| a.phase == Phase::Running && a.stop.is_none())
    }
}

impl<E: Executor, P: Processes, S: Store, C: Clock, M: MemoryReader> Scheduler<E, P, S, C, M> {
    /// Returns whether somebody has been told to stop.
    pub(super) fn watch(&mut self) -> bool {
        if self.is_busy() || self.book.is_watching() {
            self.refresh();
        } else {
            // From now on nobody looks, so nobody knows either.
            (self.helpless, self.disk_free_mb, self.measured_ms) = (false, None, None);
        }
        if !std::mem::take(&mut self.fresh) {
            return false;
        }
        // Other numbers, so perhaps another job fits.
        self.dirty = true;
        self.note_use();
        let mut told = self.stop_whoever_is_over_its_limit();
        told |= self.make_room();
        // Whatever can wait for a slow disk comes after what cannot. Whoever is
        // to be stopped has not been told yet.
        if !told {
            self.write_down_use();
        }
        self.shorten_logs();
        self.mind_the_gpu();
        told
    }

    /// Take new readings, unless the last ones are recent.
    pub(super) fn refresh(&mut self) {
        let now_ms = self.clock.elapsed_ms();
        let every_ms = self.rules.check_every_ms;
        if self
            .measured_ms
            .is_some_and(|at| now_ms.saturating_sub(at) < every_ms)
        {
            return;
        }
        self.last = self.memory.read().ok();
        let reading = self.last.map(|m: Memory| Reading {
            at_ms: now_ms,
            available_mb: m.available / MB,
            pressure: m.pressure,
            pages_back: m.decompressions.saturating_add(m.swapins),
            swap_mb: m.swap_used / MB,
        });
        self.gauge.read(reading, &self.rules);
        self.disk_free_mb = self.exec.free_disk_mb().ok();
        self.measure_jobs();
        self.stepped_ms = self
            .measured_ms
            .map_or(0, |at| now_ms.saturating_sub(at))
            .min(LONGEST_STEP_MS);
        self.measured_ms = Some(now_ms);
        self.fresh = true;
    }

    pub(super) fn measure_jobs(&mut self) {
        let now_ms = self.clock.elapsed_ms();
        for (&id, live) in &mut self.live {
            let there = live.active().is_some() || live.entry.job.left_behind;
            let Some(run) = live.entry.attempt.as_ref().filter(|_| there) else {
                continue;
            };
            if let Some((_, since_ms)) = &live.unmeasurable
                && now_ms.saturating_sub(*since_ms) < FAULT_PAUSE_MS
            {
                continue;
            }
            let most_mb = live.entry.job.stop_mb.unwrap_or(u64::MAX);
            let measure = || self.procs.usage(id, run.n, run.held_mb.min(most_mb));
            match catch_unwind(AssertUnwindSafe(measure)) {
                Ok(used) => (live.used, live.unmeasurable) = (used, None),
                // One odd job must not keep us from looking after the others.
                // What it used last still counts. Anything else would be a
                // guess, and nobody is stopped for a guess.
                Err(crash) => {
                    live.used.complete = false;
                    live.unmeasurable = Some((own_fault(crash, self.survives_faults), now_ms));
                }
            }
        }
    }

    /// Whoever uses more than it asked for will not give it back, so set more
    /// aside for it.
    fn note_use(&mut self) {
        for (&id, live) in &mut self.live {
            let used_mb = live.used.mb;
            let Some(run) = live.entry.attempt.as_mut().filter(|a| a.is_active()) else {
                continue;
            };
            run.peak_mb = run.peak_mb.max(used_mb).max(live.used.once_mb);
            if used_mb > run.held_mb {
                let event = Event {
                    kind: "uses_more",
                    text: format!(
                        "run {} uses {}, {} were set aside for it",
                        run.n,
                        size(used_mb),
                        size(run.held_mb)
                    ),
                };
                self.news.insert(id, event);
                run.held_mb = state::with_margin(used_mb);
            }
        }
    }

    fn write_down_use(&mut self) {
        let (now_ms, wall) = (self.clock.elapsed_ms(), self.clock.wall_ms());
        self.news.retain(|id, _| self.live.contains_key(id));
        for (id, live) in &mut self.live {
            // The rest has time until the next round.
            if self.clock.elapsed_ms().saturating_sub(now_ms) > LONGEST_WRITE_MS {
                break;
            }
            let (saved_mb, saved_ms) = live.peak_saved;
            let event = self.news.get(id);
            let Some((peak_mb, held_mb)) = live.active().map(|run| (run.peak_mb, run.held_mb))
            else {
                self.news.remove(id);
                continue;
            };
            // What is not in the ledger is lost if we end now. So a big step
            // is written down at once, which happens a few times in a run.
            let more_mb = peak_mb.saturating_sub(saved_mb);
            let is_late = now_ms.saturating_sub(saved_ms) >= MINUTE_MS;
            let due = more_mb > 0 && (is_late || more_mb * BIG_STEPS >= held_mb);
            if !(event.is_some() || due) || live.unsaved.is_some() {
                continue;
            }
            match self.store.save(&live.entry, event, wall) {
                Ok(()) => {
                    live.peak_saved = (peak_mb, now_ms);
                    self.news.remove(id);
                }
                Err(error) => self.trouble = Some(error.to_string()),
            }
        }
    }

    /// Usually the supervisor does this. What is left of a run without one can
    /// still write.
    fn shorten_logs(&mut self) {
        for (&id, live) in &self.live {
            if (live.orphan || live.entry.job.left_behind)
                && let Some(run) = &live.entry.attempt
            {
                // Tried again in a second.
                let _ = self.exec.shorten_log(id, run.n, self.rules.log_max_mb);
            }
        }
    }

    fn stop_whoever_is_over_its_limit(&mut self) -> bool {
        let over: Vec<JobId> = self
            .live
            .iter()
            .filter(|(_, l)| {
                l.is_working() && l.entry.job.stop_mb.is_some_and(|most| l.used.mb > most)
            })
            .map(|(&id, _)| id)
            .collect();
        let any = !over.is_empty();
        for id in over {
            // One that cannot be written down is tried again in a second.
            let grace_secs = self.rules.stop_grace_secs;
            let _ = self.request_stop(id, StopWhy::OverLimit, "the scheduler", false, grace_secs);
        }
        any
    }

    /// Whoever was asked to end because of its own limit is not killed for that.
    /// But if memory runs out, it must not be better off than the others.
    fn insist(&mut self) -> bool {
        let over: Vec<JobId> = self
            .live
            .iter()
            .filter(|(_, l)| {
                let stop = l.active().and_then(|run| run.stop.as_ref());
                stop.is_some_and(|s| s.why == StopWhy::OverLimit && !s.force)
                    && !l.is_empty()
                    && !l.entry.job.uses_gpu
                    && self.rules.may_stop(&l.entry.job)
            })
            .map(|(&id, _)| id)
            .collect();
        let grace_secs = self.rules.stop_grace_secs;
        for &id in &over {
            self.change_stop(id, |run| {
                state::insist(run, grace_secs).then(|| {
                    format!(
                        "run {}: memory is running out, so it is killed after {grace_secs} seconds",
                        run.n
                    )
                })
            });
            if let Some(live) = self.live.get_mut(&id) {
                live.stopping_since_ms = Some(self.clock.elapsed_ms());
            }
        }
        !over.is_empty()
    }

    /// If memory runs out, stop one job, and see what that has brought.
    fn make_room(&mut self) -> bool {
        let now_ms = self.clock.elapsed_ms();
        let is_red = self.gauge.danger() >= Some(Danger::Red);
        let mut told = is_red && self.insist();
        let mut stopping = Vec::new();
        let mut candidates = Vec::new();
        for (&id, live) in &self.live {
            let Some(run) = live.active() else {
                continue;
            };
            let job = &live.entry.job;
            if live.is_empty() || run.boot_id != self.boot_id {
                // Its memory is free already.
            } else if let Some(stop) = &run.stop {
                stopping.push(Stopping {
                    id,
                    for_ms: now_ms.saturating_sub(live.stopping_since_ms.unwrap_or(now_ms)),
                    grace_secs: stop.force.then_some(stop.grace_secs),
                });
            } else if live.is_working() && self.rules.may_stop(job) {
                candidates.push(Candidate {
                    id,
                    level: self.rules.level(job.level, job.level_set, &job.cwd),
                    asked_mb: run.asked_mb,
                    used_mb: live.may_use_mb(),
                    memory_stops: job.memory_stops,
                    started_ms: run.began_ms,
                });
            }
        }
        let act = self
            .stopper
            .next(now_ms, &mut self.gauge, &stopping, &candidates, &self.rules);
        self.helpless = act == Act::Nothing
            && candidates.is_empty()
            && !self.stopper.is_waiting()
            && self.gauge.danger() >= Some(Danger::Red);
        match act {
            Act::Nothing => {}
            Act::Stop { id, grace_secs } => {
                self.needs_calm = true;
                let _ = self.request_stop(id, StopWhy::Memory, "the scheduler", false, grace_secs);
                told = true;
            }
            Act::Hurry { id, grace_secs } => {
                self.change_stop(id, |run| {
                    state::hurry(run, grace_secs)
                        .then(|| format!("run {}: only {grace_secs} seconds left", run.n))
                });
                told = true;
            }
        }
        told
    }

    /// It is stopping already, but on other terms now.
    fn change_stop(&mut self, id: JobId, change: impl FnOnce(&mut Attempt) -> Option<String>) {
        let wall = self.clock.wall_ms();
        let Some(live) = self.live.get_mut(&id) else {
            return;
        };
        let Some(run) = &mut live.entry.attempt else {
            return;
        };
        let Some(text) = change(run) else {
            return;
        };
        // That counts from now, whatever has gone wrong with it before.
        live.tell_again();
        live.fault = None;
        let event = Event {
            kind: "stopping",
            text,
        };
        if let Err(error) = self.store.save(&live.entry, Some(&event), wall) {
            live.unsaved.get_or_insert(event);
            self.trouble = Some(error.to_string());
        }
    }

    fn mind_the_gpu(&mut self) {
        let now_ms = self.clock.elapsed_ms();
        let now = super::secs(self.clock.wall_ms());
        self.book.mind_the_clock(now);
        let mut on_gpu = self.live.values().filter(|l| l.entry.job.uses_gpu);
        let present = on_gpu.any(|l| l.active().is_some() || l.entry.job.left_behind);
        if let Some(memory) = self.last {
            let wired_mb = memory.wired / MB;
            self.book
                .watch_wired(present, wired_mb, &self.boot_id, now_ms, &self.rules);
        }
        self.keep_book();
    }

    /// Save the book on GPU jobs if there is anything new in it.
    pub(super) fn keep_book(&mut self) {
        if self.book == self.book_saved {
            return;
        }
        let wall = self.clock.wall_ms();
        match self.store.save_book(&self.book, None, wall) {
            Ok(()) => self.book_saved = self.book.clone(),
            Err(error) => self.failed(&error),
        }
    }
}
