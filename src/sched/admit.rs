//! Which jobs start now, and what the others wait for.

use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::BTreeMap;

use super::watch::MB;
use super::{
    CANNOT_LOOK, Clock, Entry, Event, Executor, Live, MemoryReader, NoStart, Processes, ROUND_MS,
    Scheduler, State, Store, StoreError, illegal, secs,
};
use crate::core::admission::{Active, Gpu, Hold, Plan, Wait, Waiting, plan};
use crate::core::crashes::Trust;
use crate::core::gpu::Allowed;
use crate::core::model::{JobId, Line, Phase};
use crate::core::order::{Facts, seats};
use crate::core::reconcile::{Count, Verdict};
use crate::core::shares::{self, GPU};
use crate::core::state;
use crate::core::units::size;
use crate::mac::spawn;
use crate::ports::NoLaunch;

/// If more could start, they do in the next round, after everything else.
const MOST_AT_ONCE: usize = 16;
/// If nobody can be started, whoever it is, try again after so long.
const NO_START_MS: u64 = 5_000;

impl<E: Executor, P: Processes, S: Store, C: Clock, M: MemoryReader> Scheduler<E, P, S, C, M> {
    /// Start whatever may start now. Returns whether anything did.
    pub(super) fn admit(&mut self) -> bool {
        if !self.live.values().any(Live::is_waiting) || !std::mem::take(&mut self.dirty) {
            return false;
        }
        self.send_away_who_never_fits();
        let mut started = 0;
        let mut soon = false;
        let begun_ms = self.clock.elapsed_ms();
        loop {
            let now_ms = self.clock.elapsed_ms();
            if started == MOST_AT_ONCE || now_ms.saturating_sub(begun_ms) >= ROUND_MS {
                (self.dirty, soon) = (true, true);
                break;
            }
            self.others_first = self.crashes.held_since().is_some();
            let mut plan = self.look_ahead();
            if self.others_first && plan.start.is_none() {
                self.others_first = false;
                plan = self.look_ahead();
            }
            // If one of them has brought us down, the next ones start one at a
            // time, or nobody could say which one it was.
            if self.closed.is_none() && self.crashes.is_in_doubt() && self.somebody_starts(now_ms) {
                self.closed = Some(
                    "after a start that went wrong one job starts at a time, until one runs".into(),
                );
                self.dirty = true;
            }
            if self.closed.is_some() {
                break;
            }
            self.keep_free(&plan);
            let Some(id) = plan.start else {
                break;
            };
            match self.start(id) {
                Ok(true) => {
                    started += 1;
                    for passed in plan.passes {
                        if let Some(live) = self.live.get_mut(&passed) {
                            live.entry.job.line.pass(id);
                        }
                    }
                }
                Ok(false) => soon = true,
                Err(error) => {
                    self.failed(&error);
                    self.reload(id);
                    break;
                }
            }
        }
        self.save_lines();
        soon || started > 0
    }

    /// Somebody has been told to start, and it is not clear yet whether that
    /// has worked. One that stays unclear for ever keeps nobody out.
    fn somebody_starts(&self, now_ms: u64) -> bool {
        let limit_ms = self.rules.start_timeout_ms;
        self.live.values().any(|l| {
            l.active().is_some_and(|run| run.phase == Phase::Starting)
                && l.fault.is_none()
                && now_ms.saturating_sub(l.since_ms) < limit_ms
        })
    }

    /// They could not be read, so others are in use for the time being. Those say
    /// nothing about jobs that were submitted before.
    pub(super) fn are_settings_missing(&self) -> bool {
        self.config_fault.as_ref().is_some_and(|f| f.closed)
    }

    /// The settings may have changed, now or while nobody was there. Whoever
    /// asks for more than any job can have would wait for ever.
    pub(super) fn send_away_who_never_fits(&mut self) {
        if self.are_settings_missing() {
            return;
        }
        let wall = self.clock.wall_ms();
        let most_mb = self.rules.most_mb();
        let begun_ms = self.clock.elapsed_ms();
        for live in self.live.values_mut() {
            if !live.is_waiting() || self.trouble.is_some() {
                continue;
            }
            let never = shares::never_fits(&live.entry.job.shares, &self.rules.shares);
            if live.entry.job.ask_mb <= most_mb && never.is_none() {
                continue;
            }
            if self.clock.elapsed_ms().saturating_sub(begun_ms) >= ROUND_MS {
                // The others have their turn in the next round.
                self.dirty = true;
                break;
            }
            let mut entry = live.entry.clone();
            let need_mb = entry.job.need_mb;
            let event = if need_mb <= most_mb && never.is_none() {
                entry.job.ask_mb = most_mb;
                None
            } else {
                let reason = match never {
                    Some(why) if need_mb <= most_mb => {
                        format!("with the settings in use it could never start: {why}")
                    }
                    _ => format!(
                        "it asks for {}, and with the settings in use jobs can have at most {}",
                        size(need_mb),
                        size(most_mb)
                    ),
                };
                if state::end_waiting(&mut entry.job, State::GaveUp, reason.clone(), wall).is_err()
                {
                    continue;
                }
                Some(Event {
                    kind: State::GaveUp.as_str(),
                    text: reason,
                })
            };
            match self.store.save(&entry, event.as_ref(), wall) {
                Ok(()) => live.entry = entry,
                Err(error) => self.trouble = Some(error.to_string()),
            }
        }
    }

    /// Find out who comes next and what everybody waits for. Starts nothing.
    pub(super) fn look_ahead(&mut self) -> Plan {
        let now_ms = self.clock.elapsed_ms();
        self.count_calm(now_ms);
        self.give_places(now_ms);
        let available_mb = self.available_mb();
        self.closed = self.why_closed(now_ms, available_mb.is_some());
        let waiting: Vec<Waiting> = self
            .waiting()
            .map(|l| Waiting {
                facts: self.facts_of(l, now_ms),
                hold: self.hold(l, now_ms),
                mem_kept_ms: l.entry.job.line.mem_kept_ms,
                shares_kept_ms: l.entry.job.line.shares_kept_ms,
                outside_ms: l.outside_since_ms.map_or(0, |at| now_ms.saturating_sub(at)),
            })
            .collect();
        let active: Vec<Active> = self
            .live
            .iter()
            .filter(|(_, l)| l.is_there() || l.is_ending())
            .filter_map(|(&id, l)| {
                let run = l.active()?;
                // Nothing is set aside any more for one that is ending. What is
                // left of it counts like what others have left behind.
                let is_there = l.is_there();
                Some(Active {
                    id,
                    uses_gpu: is_there && l.entry.job.uses_gpu,
                    shares: l.entry.job.shares.clone(),
                    held_mb: if is_there { run.held_mb } else { 0 },
                    used_mb: if is_there { l.used.mb } else { 0 },
                    started_ms: run.began_ms,
                    stuck: self.is_stuck(l, now_ms),
                })
            })
            .collect();
        let gpu = self.gpu();
        let plan = plan(
            now_ms,
            available_mb.unwrap_or(0),
            &waiting,
            &active,
            &gpu,
            &self.rules,
        );
        for (ahead, (id, waits)) in plan.line.iter().enumerate() {
            let live = self.live.get_mut(id).expect("still there");
            live.ahead = Some(ahead);
            live.waits.clone_from(waits);
            let outside = |wait: &Wait| matches!(wait, Wait::Memory { outside: true, .. });
            let outside = waits.iter().any(outside);
            live.outside_since_ms = outside.then(|| live.outside_since_ms.unwrap_or(now_ms));
            live.after.clear();
            live.after.extend(plan.after.get(id).into_iter().flatten());
        }
        plan
    }

    /// It should have stopped long ago.
    pub(super) fn is_stuck(&self, live: &Live, now_ms: u64) -> bool {
        let since_ms = live.stopping_since_ms.unwrap_or(now_ms);
        live.active().is_some_and(|run| run.stop.is_some())
            && now_ms.saturating_sub(since_ms) >= self.rules.stuck_after_ms
    }

    pub(super) fn stuck_on_gpu(&self) -> Option<JobId> {
        let now_ms = self.clock.elapsed_ms();
        let mut on_gpu = self.live.values().filter(|l| l.entry.job.uses_gpu);
        let stuck = on_gpu.find(|l| self.is_stuck(l, now_ms) && !l.is_empty())?;
        Some(stuck.entry.job.id)
    }

    pub(super) fn waiting(&self) -> impl Iterator<Item = &Live> {
        self.live.values().filter(|l| l.is_waiting())
    }

    fn facts_of(&self, live: &Live, now_ms: u64) -> Facts {
        let job = &live.entry.job;
        Facts {
            id: job.id,
            level: self.rules.level(job.level, job.level_set, &job.cwd),
            folder: job.cwd.clone(),
            submitter: job.submitted_by.clone(),
            need_mb: job.ask_mb,
            least_mb: state::least_mb(job, live.entry.attempt.as_ref()),
            uses_gpu: job.uses_gpu,
            shares: job.shares.clone(),
            can_stop: job.can_stop,
            waited_ms: if live.was_held {
                0
            } else {
                now_ms.saturating_sub(job.line.since_ms)
            },
            line_no: job.line.number,
            place: job.line.place,
            passed_over: job.line.passed_over,
            memory_stops: job.memory_stops,
            held: match self.hold(live, now_ms) {
                Some(Hold::LeftBehind | Hold::Calm { .. } | Hold::Tried) => true,
                Some(Hold::Backoff) => false,
                // Other programs may be in the way for days.
                None => job.takes_gpu() && self.is_gpu_blocked() || live.outside_since_ms.is_some(),
            },
        }
    }

    /// No GPU job may start until somebody does something about it.
    fn is_gpu_blocked(&self) -> bool {
        let now = secs(self.clock.wall_ms());
        self.book.allowed(now, &self.rules) == Allowed::Held || self.stuck_on_gpu().is_some()
    }

    /// Waiting for calm is not waiting for memory, so it only begins to wait
    /// when that is over.
    fn count_calm(&mut self, now_ms: u64) {
        let calm = |l: &Live| matches!(self.hold(l, now_ms), Some(Hold::Calm { .. }));
        let held: Vec<JobId> = self
            .waiting()
            .filter(|l| calm(l))
            .map(|l| l.entry.job.id)
            .collect();
        for (id, live) in &mut self.live {
            if held.contains(id) {
                live.was_held = true;
            } else if std::mem::take(&mut live.was_held) {
                live.entry.job.line.since_ms = now_ms;
            }
        }
    }

    /// One job of each submitter stands in line at a time.
    fn give_places(&mut self, now_ms: u64) {
        let facts: Vec<Facts> = self.waiting().map(|l| self.facts_of(l, now_ms)).collect();
        for (id, place) in seats(&facts, self.last_place) {
            self.last_place = self.last_place.max(place);
            let live = self.live.get_mut(&id).expect("still there");
            live.entry.job.line.place = Some(place);
        }
    }

    /// Measure the machine, the jobs, and the machine again. Whatever happens
    /// in between, the smaller number is not too optimistic.
    fn available_mb(&mut self) -> Option<u64> {
        let before = self.memory.read().ok()?;
        self.measure_jobs();
        let after = self.memory.read().ok()?;
        Some(before.available.min(after.available) / MB)
    }

    /// A reason why no job at all may start.
    fn why_closed(&mut self, now_ms: u64, readable: bool) -> Option<Cow<'static, str>> {
        if self.needs_calm && self.gauge.quiet_ms(now_ms) >= self.rules.calm_ms {
            self.needs_calm = false;
        }
        if self.trouble.is_some() {
            return Some("nothing starts while the ledger cannot be written".into());
        }
        if self.config_fault.as_ref().is_some_and(|f| f.closed) {
            return Some("nothing starts until the configuration is repaired".into());
        }
        let now = secs(self.clock.wall_ms());
        if let Trust::None { until } = self.crashes.trust(now, self.rules.start_pause_secs) {
            return Some(
                format!(
                    "different jobs could not be started, or the scheduler has crashed over them, so it only tries one now and then; the next one in {} seconds",
                    until - now
                )
                .into(),
            );
        }
        if self.is_disk_low() {
            return Some("nothing starts while so little room is left on the disk".into());
        }
        if !readable || self.gauge.danger().is_none() {
            return Some("nothing starts while the memory of the machine cannot be read".into());
        }
        if !self.gauge.may_start() {
            let why = self.gauge.why();
            return Some(if why.is_empty() {
                "macOS warns that memory is short, so the machine is watched for a few seconds first"
                    .into()
            } else {
                why.to_owned().into()
            });
        }
        if self.needs_calm {
            let secs = self.rules.calm_ms / 1_000;
            return Some(
                format!(
                    "memory has run out before, so the machine has to be calm for {secs} seconds"
                )
                .into(),
            );
        }
        if let Some(last) = &self.no_start
            && now_ms < last.at_ms + NO_START_MS
        {
            return Some(last.why.clone().into());
        }
        if now_ms < self.not_before_ms {
            return Some(
                "somebody else has stopped a job; in case the machine is shutting down, nothing starts for a moment"
                    .into(),
            );
        }
        None
    }

    fn hold(&self, live: &Live, now_ms: u64) -> Option<Hold> {
        let job = &live.entry.job;
        if job.left_behind {
            return Some(Hold::LeftBehind);
        }
        if now_ms < live.not_before_ms {
            return Some(Hold::Backoff);
        }
        if self.others_first && self.crashes.has_had_its_turn(job.id) {
            return Some(Hold::Tried);
        }
        let calm_ms = self.gauge.calm_ms(now_ms);
        let left_ms = self.rules.calm_second_ms.saturating_sub(calm_ms);
        (job.state == State::Requeued && job.memory_stops >= 2 && left_ms > 0)
            .then_some(Hold::Calm { left_ms })
    }

    /// The most that GPU jobs may use together. `None`: nobody knows.
    pub(super) fn gpu_limit_mb(&self) -> Option<u64> {
        let system = self.gpu_system_mb.flatten()?;
        Some(match self.rules.gpu_mem_limit_mb {
            Some(fixed) => fixed.min(system),
            None => (system * self.rules.gpu_mem_percent).div_ceil(100),
        })
    }

    /// What GPU jobs use that is not counted with a running job.
    pub(super) fn gpu_left_behind_mb(&self) -> u64 {
        let on_gpu = || self.live.values().filter(|l| l.entry.job.uses_gpu);
        let over = on_gpu().filter(|l| l.active().is_none() || l.is_empty());
        // Several jobs may have started the same one, as far as we know.
        let others: BTreeMap<u64, u64> = on_gpu().flat_map(|l| l.used.others.clone()).collect();
        over.map(|l| l.used.mb).sum::<u64>() + others.values().sum::<u64>()
    }

    /// Jobs that are over, but something of them is still there. Nobody knows
    /// what it does on the GPU, so they keep their share, but not for ever if
    /// it may just as well be something of another job.
    pub(super) fn gpu_left_behind(&self) -> Vec<(JobId, u32)> {
        let left = |l: &Live| {
            let job = &l.entry.job;
            let is_over = l.active().is_none() && job.left_behind && !job.let_go;
            job.shares.get(GPU).copied().filter(|_| is_over)
        };
        let all = self.live.values();
        let mut over: Vec<(&Live, u32)> = all.filter_map(|l| Some((l, left(l)?))).collect();
        // The same process may be on the lists of several jobs, and nobody
        // knows whose it is. So it counts for the one that takes most.
        over.sort_by_key(|&(_, share)| Reverse(share));
        let of = |&(l, _): &(&Live, u32)| l.left_alone.iter().map(|a| a.ident.unique).collect();
        let counts = shares::have_their_own(&over.iter().map(of).collect::<Vec<_>>());
        let over = over.into_iter().zip(counts).filter(|(_, counts)| *counts);
        over.map(|((l, share), _)| (l.entry.job.id, share))
            .collect()
    }

    fn gpu(&self) -> Gpu {
        let allowed = self.book.allowed(secs(self.clock.wall_ms()), &self.rules);
        Gpu {
            slots: match allowed {
                Allowed::Held => 0,
                Allowed::OneForNow { .. } => 1,
                Allowed::Slots(slots) => slots,
            },
            limit_mb: self.gpu_limit_mb(),
            closed: allowed == Allowed::Held,
            // A moment after the start macOS has answered, one way or another.
            unknown: self.gpu_system_mb.is_none(),
            left_behind_mb: self.gpu_left_behind_mb(),
            left_behind: self.gpu_left_behind(),
        }
    }

    /// Remember since when something is kept free for whom. This does not end
    /// before the job has run, even if somebody else comes first meanwhile.
    fn keep_free(&mut self, plan: &Plan) {
        let now_ms = self.clock.elapsed_ms();
        for id in &plan.shares_for {
            let line = &mut self.live.get_mut(id).expect("still there").entry.job.line;
            line.shares_kept_ms.get_or_insert(now_ms);
        }
        if let Some(id) = &plan.mem_for {
            let line = &mut self.live.get_mut(id).expect("still there").entry.job.line;
            line.mem_kept_ms.get_or_insert(now_ms);
        }
    }

    fn save_lines(&mut self) {
        // From there on it no longer matters how many exactly have passed a job.
        // If 500 wait, all would be written again for each small one that starts.
        let enough = self.rules.big_job_passes;
        let is_new = |live: &&Live| {
            let (now, saved) = (&live.entry.job.line, &live.line_saved);
            let known = saved.passed_over;
            if now.passed_over == known || known >= enough && now.passed_over < 2 * known {
                Line {
                    passed_over: known,
                    passed_by: saved.passed_by.clone(),
                    ..now.clone()
                } != *saved
            } else {
                true
            }
        };
        let changed: Vec<_> = self
            .waiting()
            .filter(is_new)
            .map(|l| (l.entry.job.id, l.entry.job.line.clone()))
            .collect();
        if changed.is_empty() {
            return;
        }
        match self.store.save_lines(&changed) {
            Ok(()) => {
                for (id, line) in changed {
                    self.live.get_mut(&id).expect("still there").line_saved = line;
                }
            }
            Err(error) => self.failed(&error),
        }
    }

    /// Start the next run. Returns whether it has been handed to a supervisor.
    fn start(&mut self, id: JobId) -> Result<bool, StoreError> {
        let now_ms = self.clock.elapsed_ms();
        let live = self.live.get_mut(&id).expect("called for a live job");
        let mut entry = live.entry.clone();
        // Never rely on having looked when the last run ended. If nobody could be
        // started for that one, nothing has changed since somebody looked.
        if let Some(last) = &live.entry.attempt
            && last.boot_id == self.boot_id
            && !live.never_began
        {
            let Ok(there) = self.procs.look(id, last.n, None) else {
                live.note = CANNOT_LOOK.into();
                live.unclear_ms.get_or_insert(now_ms);
                live.not_before_ms = now_ms + 1_000;
                return Ok(false);
            };
            live.unclear_ms = None;
            if !there.is_empty() {
                (entry.job.left_behind, entry.job.let_go) = (true, false);
                let event = Event {
                    kind: "left_behind",
                    text: format!("something of run {} is still there", last.n),
                };
                Self::save(&mut self.store, &self.clock, live, entry, event)?;
                return Ok(false);
            }
            self.procs.forget(id);
        }
        if !self.exec.is_complete(id) {
            // As a run that comes to nothing, so that the exit code of an
            // earlier one is not taken for that of this one.
            let wall = self.clock.wall_ms();
            let mut attempt =
                state::begin(&mut entry.job, &self.boot_id, now_ms, wall).map_err(illegal)?;
            let verdict = Verdict {
                state: State::Failed,
                phase: Phase::Ended,
                count: Count::Nothing,
                exit_code: None,
                signal: None,
                reason: "its files are gone; submit it again".into(),
                left_behind: false,
            };
            let most_mb = self.rules.most_mb();
            state::conclude(
                &mut entry.job,
                &mut attempt,
                &verdict,
                most_mb,
                now_ms,
                wall,
            )
            .map_err(illegal)?;
            entry.attempt = Some(attempt);
            let event = Event {
                kind: State::Failed.as_str(),
                text: verdict.reason,
            };
            Self::save(&mut self.store, &self.clock, live, entry, event)?;
            self.dirty = true;
            return Ok(false);
        }
        if entry.job.uses_gpu
            && let Some(memory) = self.last
        {
            // What is locked before the first GPU job, not during it.
            self.book
                .watch_wired(true, memory.wired / MB, &self.boot_id, now_ms, &self.rules);
            self.keep_book();
        }
        let wall = self.clock.wall_ms();
        if self.crashes.trust(secs(wall), self.rules.start_pause_secs) == Trust::One {
            // Before it is tried, because perhaps nobody is there afterwards.
            let mut crashes = self.crashes.clone();
            crashes.trying(id, secs(wall));
            self.store.save_crashes(&crashes)?;
            self.crashes = crashes;
        }
        let live = self.live.get_mut(&id).expect("still there");
        let attempt = state::begin(&mut entry.job, &self.boot_id, now_ms, wall).map_err(illegal)?;
        let n = attempt.n;
        entry.attempt = Some(attempt);
        let event = Event {
            kind: "starting",
            text: format!("run {n}"),
        };
        *live = Live {
            entry: live.entry.clone(),
            ..Live::new(
                Entry {
                    job: entry.job.clone(),
                    attempt: entry.attempt.clone(),
                },
                now_ms,
            )
        };
        Self::save(&mut self.store, &self.clock, live, entry, event)?;
        self.procs.follow(&[(id, n)]);
        let Err(why) = self.exec.launch(id, n, self.rules.log_max_mb) else {
            return Ok(true);
        };
        // There is no supervisor that could still come, so this run is over
        // whether that can be written into the folder of the job or not.
        let _ = self.exec.withdraw(id);
        live.voided = true;
        live.never_began = true;
        match why {
            NoLaunch::Job(error) => live.no_launch = Some(error.to_string()),
            NoLaunch::Anybody(error) => {
                live.excused = true;
                self.no_start = Some(if spawn::is_crowded(&error) {
                    NoStart::no_room(now_ms, error)
                } else {
                    NoStart {
                        at_ms: now_ms,
                        alarm: "cannot_start",
                        why: format!(
                            "the program that looks after a job cannot be started, so nothing starts for a few seconds: {error}"
                        ),
                    }
                });
            }
        }
        Ok(false)
    }
}
