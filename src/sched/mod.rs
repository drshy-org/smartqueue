//! The scheduler: asks the rules what to do about each job and carries it out.
//!
//! Always in this order: decide, save to the ledger, act. A crash at any point
//! leaves a ledger from which the next start can work out what happened.

mod admit;
mod alarms;
mod records;
mod requests;
#[cfg(test)]
mod tests;
mod watch;

use std::any::Any;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use crate::asking::{Act, Asked, Terms};
use crate::clean;
use crate::core::admission::Wait;
use crate::core::crashes::Crashes;
use crate::core::gpu::Book;
use crate::core::model::{Attempt, Ending, Job, JobId, Line, Phase, State, StopWhy};
use crate::core::pressure::Gauge;
use crate::core::reconcile::{Boot, Count, Facts, Note, Paper, Step, decide};
use crate::core::rules::Rules;
use crate::core::shares::GPU;
use crate::core::state;
use crate::core::victim::Stopper;
use crate::files::exit;
use crate::ports::{
    Alarm, Clock, Entry, Event, Executor, Ident, LeftAlone, Memory, MemoryReader, Papers, Presence,
    PreviousBoot, Processes, Rebuilt, StopOrder, Store, StoreError, Usage,
};

pub use requests::{GpuState, MachineState, Overview, Refusal, Retry, ShareState, View, WriteJob};

/// How soon the scheduler wants to look again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pace {
    /// Something is starting or stopping.
    Soon,
    Second,
    /// Only something that finished jobs have left behind.
    Slow,
    /// Only the memory of the last GPU jobs, which should come back.
    Minute,
    /// Nothing to look after at all.
    Never,
}

impl Pace {
    pub fn ms(self) -> Option<u64> {
        match self {
            Pace::Soon => Some(50),
            Pace::Second => Some(1_000),
            Pace::Slow => Some(10_000),
            Pace::Minute => Some(60_000),
            Pace::Never => None,
        }
    }
}

/// What the scheduler knows about an unfinished job beyond the ledger. All of
/// it can be lost at any time.
struct Live {
    entry: Entry,
    supervisor: Option<Ident>,
    /// When the run was started, or withdrawn if it was.
    since_ms: u64,
    voided: bool,
    /// Nobody could be started for it, so there is nothing to find out about
    /// this run.
    never_began: bool,
    must_void: bool,
    /// Why it could not be started has nothing to do with the job.
    excused: bool,
    /// Its supervisor has ended before it did anything.
    vanished: bool,
    /// Why nobody could even try to start it.
    no_launch: Option<String>,
    /// It was about to start when the scheduler came to an end, and whether
    /// that was a crash.
    cut_off: Option<bool>,
    main_ended_ms: Option<u64>,
    /// When we passed the request to stop on, in this life of the scheduler,
    /// and whether the supervisor has got it.
    told_ms: Option<u64>,
    heard: bool,
    /// Since when the files of the run cannot be read, if so.
    unreadable_ms: Option<u64>,
    /// Since when it is not clear who holds its lock, if so.
    unclear_ms: Option<u64>,
    /// Processes that we have asked to stop ourselves.
    asked: Asked,
    not_before_ms: u64,
    /// It was waiting for the machine to be calm in the last round.
    was_held: bool,
    members: usize,
    /// Of those, the ones that we may stop.
    own: usize,
    left_alone: Vec<LeftAlone>,
    /// The job is over, and since then nothing is left but what may have come
    /// out of any other one as well.
    anybodys_since_ms: Option<u64>,
    had_members: bool,
    /// Its supervisor is gone, so nobody else keeps its log short.
    orphan: bool,
    note: Cow<'static, str>,
    used: Usage,
    /// The highest use that is in the ledger, and since when it is.
    peak_saved: (u64, u64),
    /// Since when the run is to be stopped, as far as this scheduler knows.
    stopping_since_ms: Option<u64>,
    /// The line as it is in the ledger.
    line_saved: Line,
    /// Where it stands in line, what it waits for, and the running jobs that
    /// have to end before that. As of the last round.
    ahead: Option<usize>,
    waits: Vec<Wait>,
    /// Since when other programs have so much that it would not even fit alone.
    outside_since_ms: Option<u64>,
    after: Vec<JobId>,
    /// The ledger did not take this change in time, but it was made.
    unsaved: Option<Event>,
    /// Something about this job contradicts itself, and since when. It stays
    /// as it is, and the others go on.
    fault: Option<(String, u64)>,
    /// The same about measuring it.
    unmeasurable: Option<(String, u64)>,
}

/// Nothing could be started, and that has nothing to do with the job.
struct NoStart {
    at_ms: u64,
    alarm: &'static str,
    why: String,
}

impl Live {
    fn new(entry: Entry, now_ms: u64) -> Self {
        let stop = entry.attempt.as_ref().and_then(|a| a.stop.as_ref());
        let is_stopping = stop.is_some_and(|s| s.done_at.is_none());
        Live {
            line_saved: entry.job.line.clone(),
            peak_saved: (entry.attempt.as_ref().map_or(0, |a| a.peak_mb), now_ms),
            stopping_since_ms: is_stopping.then_some(now_ms),
            entry,
            supervisor: None,
            since_ms: now_ms,
            voided: false,
            never_began: false,
            must_void: false,
            excused: false,
            vanished: false,
            no_launch: None,
            cut_off: None,
            main_ended_ms: None,
            told_ms: None,
            heard: false,
            unreadable_ms: None,
            unclear_ms: None,
            asked: Asked::default(),
            not_before_ms: 0,
            was_held: false,
            members: 0,
            own: 0,
            left_alone: Vec::new(),
            anybodys_since_ms: None,
            had_members: false,
            orphan: false,
            note: "".into(),
            used: Usage::default(),
            ahead: None,
            waits: Vec::new(),
            outside_since_ms: None,
            after: Vec::new(),
            unsaved: None,
            fault: None,
            unmeasurable: None,
        }
    }

    fn is_finished(&self) -> bool {
        self.entry.job.state.is_finished()
    }

    fn active(&self) -> Option<&Attempt> {
        self.entry.attempt.as_ref().filter(|a| a.is_active())
    }

    /// Everything that could be stopped is gone, only the end of the run is not
    /// on record yet. Perhaps its result cannot be written, or something is
    /// left that is not stopped.
    fn is_empty(&self) -> bool {
        self.had_members && self.own == 0 && self.active().is_some()
    }

    /// It has begun, and something of it is there or is about to be. Until then
    /// it keeps its memory.
    fn is_there(&self) -> bool {
        self.active().is_some() && !self.is_empty()
    }

    /// It is not over, and nothing is left of it but what nobody stops. So it
    /// still has its shares.
    fn is_ending(&self) -> bool {
        self.is_empty() && !self.left_alone.is_empty()
    }

    /// The request to stop has to go out again, with other terms.
    fn tell_again(&mut self) {
        (self.told_ms, self.heard) = (None, false);
    }

    /// This is what the ledger says. Only the use may be higher by now.
    fn take_over(&mut self, entry: Entry) {
        let seen = std::mem::replace(&mut self.entry, entry).attempt;
        if let (Some(run), Some(seen)) = (&mut self.entry.attempt, seen)
            && run.n == seen.n
        {
            run.peak_mb = run.peak_mb.max(seen.peak_mb);
            run.held_mb = run.held_mb.max(seen.held_mb);
            run.partly_seen |= seen.partly_seen;
        }
    }

    fn is_waiting(&self) -> bool {
        self.active().is_none() && self.entry.job.state.is_waiting()
    }

    /// What it uses. If that cannot be measured, what it has used last, or if
    /// that is not known either, what it has asked for.
    fn may_use_mb(&self) -> u64 {
        match (&self.unmeasurable, self.active()) {
            (Some(_), Some(run)) if self.used.mb == 0 => run.asked_mb,
            _ => self.used.mb,
        }
    }

    fn is_stopping(&self) -> bool {
        self.active().is_some_and(|run| run.stop.is_some())
    }
}

pub struct Scheduler<E, P, S, C, M> {
    exec: E,
    procs: P,
    store: S,
    clock: C,
    memory: M,
    boot_id: String,
    previous: PreviousBoot,
    rules: Rules,
    live: BTreeMap<JobId, Live>,
    /// The ledger does not take anything at the moment. Then nothing new is
    /// started.
    trouble: Option<String>,

    gauge: Gauge,
    stopper: Stopper,
    /// The last reading, and when it was taken.
    last: Option<Memory>,
    measured_ms: Option<u64>,
    /// How much time the last reading stands for.
    stepped_ms: u64,
    /// Nothing has been done about it yet.
    fresh: bool,
    /// What is still to be written down about how much memory jobs use.
    news: BTreeMap<JobId, Event>,
    /// Memory is running out, and there is no job that may be stopped.
    helpless: bool,
    disk_free_mb: Option<u64>,
    /// A job was stopped because of memory, so the machine has to be calm for
    /// a while before anything starts.
    needs_calm: bool,
    /// The last time that nobody could be started, until somebody is.
    no_start: Option<NoStart>,
    /// Whom to look after first in the next round, see [`ROUND_MS`].
    turns: [JobId; 2],
    /// The scheduler has trouble with starting jobs, so those come first that
    /// it has not tried since.
    others_first: bool,
    /// Somebody else has asked a job to stop. Perhaps macOS is shutting down.
    not_before_ms: u64,
    /// Something has changed, so a job that could not start perhaps can.
    dirty: bool,
    /// Why nothing at all may start right now.
    closed: Option<Cow<'static, str>>,
    last_line_no: i64,
    last_place: i64,

    /// How often the scheduler itself has come to an unexpected end.
    crashes: Crashes,
    /// Whether to go on with the other jobs if looking after one of them makes
    /// this program crash.
    pub survives_faults: bool,
    /// Runs that have ended since somebody last asked for them.
    ended: Vec<(JobId, u32)>,
    rebuilt: Option<Rebuilt>,

    book: Book,
    book_saved: Book,
    /// What macOS lets the GPU use, once we have been told. Then `None` means
    /// that it does not say.
    gpu_system_mb: Option<Option<u64>>,

    alarms: Vec<Alarm>,
    alarms_saved: Vec<Alarm>,
    /// Something is wrong with the configuration that is in force.
    config_fault: Option<ConfigFault>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigFault {
    pub text: String,
    /// Too much is unknown to start anything.
    pub closed: bool,
}

/// Where the scheduler meets the outside.
pub struct Parts<E, P, S, C, M> {
    pub exec: E,
    pub procs: P,
    pub store: S,
    pub clock: C,
    pub memory: M,
}

impl<E: Executor, P: Processes, S: Store, C: Clock, M: MemoryReader> Scheduler<E, P, S, C, M> {
    /// Load everything that is not finished. Runs that were only half started
    /// are withdrawn first, so that a late supervisor cannot surprise us.
    pub fn new(
        parts: Parts<E, P, S, C, M>,
        boot_id: &str,
        os_build: &str,
        rules: Rules,
    ) -> Result<Self, StoreError> {
        let Parts {
            exec,
            mut procs,
            mut store,
            clock,
            memory,
        } = parts;
        let (now_ms, wall) = (clock.elapsed_ms(), clock.wall_ms());
        let (previous, book) = store.open_boot(boot_id, now_ms, wall, &mut |p, book| {
            let lost = if p.clean_exit() { 0 } else { p.gpu_jobs };
            // Then nobody knows what the GPU jobs have done to this machine.
            let lost = lost.max(u32::from(p.book_lost));
            book.on_start(lost, os_build, secs(wall), &rules);
        })?;
        let mut crashes = store.crashes()?;
        // After a restart of the machine nobody can say who was at fault.
        let crashed = previous.boot_id.as_deref() == Some(boot_id) && !previous.clean_exit();
        let before = crashes.clone();
        crashes.on_start(crashed, secs(wall));
        let mut trouble = None;
        if crashes != before
            && let Err(error) = store.save_crashes(&crashes)
        {
            trouble = Some(error.to_string());
        }
        let live: BTreeMap<_, _> = store
            .unfinished()?
            .into_iter()
            .map(|entry| {
                let mut live = Live::new(entry, now_ms);
                if let Some(run) = &mut live.entry.attempt {
                    run.partly_seen |= run.is_active();
                }
                live.must_void = live.active().is_some_and(|a| a.phase == Phase::Starting);
                live.cut_off = live.must_void.then_some(crashed);
                if let Some(stop) = live.active().and_then(|a| a.stop.as_ref()) {
                    // Whoever did not stop before does not get more time now.
                    let ago_ms = u64::try_from(wall - stop.asked_at).unwrap_or(0);
                    live.stopping_since_ms = Some(now_ms.saturating_sub(ago_ms));
                }
                (live.entry.job.id, live)
            })
            .collect();
        let (last_line_no, last_place) = store.last_numbers()?;
        let alarms = store.alarms()?;
        let rebuilt = store.rebuilt()?;
        // The readings from before are gone, so take no chances.
        let for_memory =
            |run: &Attempt| run.stop.as_ref().is_some_and(|s| s.why == StopWhy::Memory);
        let needs_calm = live.values().any(|l| {
            l.entry.job.state == State::Requeued && l.entry.job.memory_stops > 0
                || l.active().is_some_and(for_memory)
        }) || store.finished(None, 20)?.iter().any(|entry| {
            let lately = |run: &Attempt| {
                let ended_at = run.ended_at.unwrap_or(0);
                wall.abs_diff(ended_at) < rules.calm_ms
            };
            let run = entry.attempt.as_ref();
            run.is_some_and(|run| for_memory(run) && lately(run))
        });
        let may_have_something = |l: &&Live| l.active().is_some() || l.entry.job.left_behind;
        let runs: Vec<_> = live
            .values()
            .filter(may_have_something)
            .filter_map(|l| Some((l.entry.job.id, l.entry.attempt.as_ref()?)))
            .filter(|(_, run)| run.boot_id == boot_id)
            .map(|(id, run)| (id, run.n))
            .collect();
        procs.follow(&runs);
        // From here on others wait for us.
        store.set_patience(rules.ledger_wait_ms);
        Ok(Scheduler {
            exec,
            procs,
            store,
            clock,
            memory,
            boot_id: boot_id.to_owned(),
            previous,
            rules,
            live,
            trouble,
            gauge: Gauge::default(),
            stopper: Stopper::default(),
            last: None,
            measured_ms: None,
            stepped_ms: 0,
            fresh: false,
            news: BTreeMap::new(),
            helpless: false,
            disk_free_mb: None,
            needs_calm,
            no_start: None,
            turns: [0; 2],
            others_first: false,
            not_before_ms: 0,
            dirty: true,
            closed: None,
            last_line_no,
            last_place,
            crashes,
            survives_faults: false,
            ended: Vec::new(),
            rebuilt,
            book_saved: book.clone(),
            book,
            gpu_system_mb: None,
            alarms_saved: alarms.clone(),
            alarms,
            config_fault: None,
        })
    }

    /// Processes of all jobs that are not stopped.
    pub fn left_alone(&self) -> impl Iterator<Item = (JobId, &LeftAlone)> {
        self.live
            .iter()
            .flat_map(|(&job, live)| live.left_alone.iter().map(move |l| (job, l)))
    }

    pub fn alarms(&self) -> &[Alarm] {
        &self.alarms
    }

    pub fn take_ended(&mut self) -> Vec<(JobId, u32)> {
        std::mem::take(&mut self.ended)
    }

    pub fn trouble(&self) -> Option<&str> {
        self.trouble.as_deref()
    }

    /// The runs that have been started and have not ended, as far as is known.
    pub fn begun(&self) -> BTreeSet<(JobId, u32)> {
        let runs = self.live.iter();
        runs.filter_map(|(&id, live)| Some((id, live.active()?.n)))
            .collect()
    }

    /// Those that are known to be going on.
    pub fn running(&self) -> BTreeSet<(JobId, u32)> {
        let runs = self.live.iter().filter_map(|(&id, live)| {
            let run = live.active()?;
            (run.phase == Phase::Running).then_some((id, run.n))
        });
        runs.collect()
    }

    /// Whether any job runs or waits.
    pub fn is_busy(&self) -> bool {
        self.live.values().any(|l| !l.is_finished())
    }

    /// How long to rest after a round, in milliseconds. If somebody has asked
    /// something meanwhile, the next look at the memory comes no later for it.
    pub fn rest_ms(&self, pace: Pace) -> Option<u64> {
        let rest_ms = pace.ms()?;
        let measured_ms = self.measured_ms.filter(|_| self.is_busy());
        Some(measured_ms.map_or(rest_ms, |at| {
            let due_ms = at + self.rules.check_every_ms;
            let until_due = due_ms.saturating_sub(self.clock.elapsed_ms());
            rest_ms.min(until_due.max(1))
        }))
    }

    /// Look at every unfinished job once and do what is due.
    pub fn tick(&mut self) -> Pace {
        for gone in self.exec.reap() {
            if let Some(live) = self.live.get_mut(&gone.job)
                && live
                    .active()
                    .is_some_and(|a| a.n == gone.n && a.phase == Phase::Starting)
            {
                live.must_void = true;
                live.excused = gone.code == Some(exit::DISK);
                live.vanished = gone.code != Some(exit::REFUSED);
            }
        }
        self.save_late();
        let mut pace = Pace::Never;
        // Whoever still has to be told to stop comes first. One that was told
        // may take hours to end, and then it is one of many.
        let (urgent, others): (Vec<JobId>, Vec<JobId>) = self
            .live
            .keys()
            .partition(|&id| self.live[id].is_stopping() && self.live[id].told_ms.is_none());
        for (group, mut ids) in [urgent, others].into_iter().enumerate() {
            // If looking takes long, not everybody has a turn in every round,
            // but somebody of each group always has.
            ids.sort_by_key(|&id| (id < self.turns[group], id));
            let begun_ms = self.clock.elapsed_ms();
            for id in ids {
                if self.clock.elapsed_ms().saturating_sub(begun_ms) >= ROUND_MS {
                    self.turns[group] = id;
                    pace = Pace::Soon;
                    break;
                }
                pace = pace.min(self.take_turn(id));
            }
        }
        if self.watch() {
            pace = Pace::Soon;
        }
        if self.admit() {
            pace = Pace::Soon;
        }
        self.live
            .retain(|_, l| !l.is_finished() || l.entry.job.left_behind || l.unsaved.is_some());
        self.update_alarms();
        if self.book.is_watching() {
            pace = pace.min(Pace::Minute);
        }
        if self.trouble.is_some() {
            pace = pace.min(Pace::Second);
        }
        pace
    }

    fn take_turn(&mut self, id: JobId) -> Pace {
        match self.look_after_safely(id) {
            Ok(wish) => wish,
            Err(error) => {
                self.reload(id);
                if let StoreError::Contradiction(why) = error {
                    let now_ms = self.clock.elapsed_ms();
                    if let Some(live) = self.live.get_mut(&id) {
                        live.fault = Some((why, now_ms));
                    }
                } else {
                    self.failed(&error);
                }
                Pace::Second
            }
        }
    }

    fn failed(&mut self, error: &StoreError) {
        self.trouble = Some(error.to_string());
    }

    /// Once the ledger takes something again, write down what had to be done
    /// without it.
    fn save_late(&mut self) {
        if let Err(error) = self.catch_up() {
            return self.failed(&error);
        }
        let wall = self.clock.wall_ms();
        if self.trouble.is_some() {
            match self.store.save_alarms(&self.alarms_saved, &[], wall) {
                Ok(()) => self.trouble = None,
                Err(error) => return self.failed(&error),
            }
        }
        let begun_ms = self.clock.elapsed_ms();
        for live in self.live.values_mut() {
            let Some(event) = &live.unsaved else {
                continue;
            };
            if self.clock.elapsed_ms().saturating_sub(begun_ms) >= ROUND_MS {
                self.trouble = Some("it takes a long time".into());
                break;
            }
            match self.store.save(&live.entry, Some(event), wall) {
                Ok(()) => live.unsaved = None,
                Err(error) => self.trouble = Some(error.to_string()),
            }
        }
    }

    fn reload(&mut self, id: JobId) {
        // Do not trust what is in memory after a failed save, unless it says
        // more than the ledger does.
        if let Some(live) = self.live.get_mut(&id).filter(|l| l.unsaved.is_none())
            && let Ok(Some(entry)) = self.store.entry(id)
        {
            live.take_over(entry);
        }
    }

    /// If the ledger was too slow, nobody knows what it has taken in the end.
    /// Read all of it again before anything else is done with it.
    fn catch_up(&mut self) -> Result<(), StoreError> {
        if !self.store.was_late() {
            return Ok(());
        }
        let mut entries = self.store.unfinished()?;
        for id in self.live.keys() {
            if !entries.iter().any(|e| e.job.id == *id) {
                entries.extend(self.store.entry(*id)?);
            }
        }
        let (last_line_no, last_place) = self.store.last_numbers()?;
        self.last_line_no = self.last_line_no.max(last_line_no);
        self.last_place = self.last_place.max(last_place);
        for entry in entries {
            self.believe(entry);
        }
        self.store.is_known_again();
        self.dirty = true;
        Ok(())
    }

    /// That is what the ledger says about a job, perhaps something else than we
    /// thought.
    fn believe(&mut self, entry: Entry) {
        let now_ms = self.clock.elapsed_ms();
        let (id, state) = (entry.job.id, entry.job.state);
        let run = |entry: &Entry| entry.attempt.as_ref().map(|a| (a.n, a.is_active()));
        match self.live.get_mut(&id) {
            Some(live) if live.unsaved.is_some() => return,
            Some(live) if run(&live.entry) == run(&entry) => live.take_over(entry),
            _ => {
                let mut live = Live::new(entry, now_ms);
                // It was about to be started, and then it was not.
                live.must_void = live.active().is_some_and(|a| a.phase == Phase::Starting);
                live.excused = live.must_void;
                self.live.insert(id, live);
            }
        }
        let live = self.live.get_mut(&id).expect("just seen");
        if live.active().is_some_and(|a| a.stop.is_some()) {
            live.stopping_since_ms.get_or_insert(now_ms);
        }
        if live.active().is_none() && !live.entry.job.left_behind {
            self.procs.forget(id);
        }
        if state == State::Succeeded {
            self.exec.forget_environment(id);
        }
    }

    fn save(
        store: &mut S,
        clock: &C,
        live: &mut Live,
        entry: Entry,
        event: Event,
    ) -> Result<(), StoreError> {
        store.save(&entry, Some(&event), clock.wall_ms())?;
        live.line_saved = entry.job.line.clone();
        live.peak_saved = (
            entry.attempt.as_ref().map_or(0, |a| a.peak_mb),
            clock.elapsed_ms(),
        );
        live.entry = entry;
        Ok(())
    }

    /// One odd job must not keep us from looking after the others.
    fn look_after_safely(&mut self, id: JobId) -> Result<Pace, StoreError> {
        let looked = catch_unwind(AssertUnwindSafe(|| self.look_after(id)));
        looked.unwrap_or_else(|crash| {
            Err(StoreError::Contradiction(own_fault(
                crash,
                self.survives_faults,
            )))
        })
    }

    fn look_after(&mut self, id: JobId) -> Result<Pace, StoreError> {
        // One look can lead to another, for example "it began" and then "it
        // has ended". The bound only guards against going round in circles.
        for _ in 0..6 {
            let now_ms = self.clock.elapsed_ms();
            let Some(live) = self.live.get_mut(&id) else {
                return Ok(Pace::Never);
            };
            if let Some((_, since_ms)) = live.fault {
                if now_ms.saturating_sub(since_ms) < FAULT_PAUSE_MS {
                    return Ok(Pace::Second);
                }
                live.fault = None;
            }
            if live.active().is_none() {
                let finished = live.is_finished();
                if live.entry.job.left_behind && !self.all_gone(id)? {
                    return Ok(if finished { Pace::Slow } else { Pace::Second });
                }
                return Ok(if finished { Pace::Never } else { Pace::Second });
            }
            if let Some(pace) = self.follow(id)? {
                return Ok(pace);
            }
        }
        Ok(Pace::Soon)
    }

    /// Look after what the last run of a job has left behind. Returns whether
    /// it is gone.
    fn all_gone(&mut self, id: JobId) -> Result<bool, StoreError> {
        let live = &self.live[&id];
        let last = live.entry.attempt.as_ref();
        let there = match last.filter(|a| self.boot_of(a) == Boot::Same) {
            Some(last) => self.procs.remaining(id, last.n),
            None => Ok(Presence::default()),
        };
        let live = self.live.get_mut(&id).expect("still there");
        let Ok(there) = there else {
            live.note = CANNOT_LOOK.into();
            return Ok(false);
        };
        live.left_alone = left_behind(&live.entry.job, &there, &self.procs);
        live.members = live.left_alone.len();
        if !there.is_empty() {
            let now_ms = self.clock.awake_ms();
            let since_ms = there
                .may_be_anybodys()
                .then(|| live.anybodys_since_ms.unwrap_or(now_ms));
            live.anybodys_since_ms = since_ms;
            let long_enough = |at| now_ms.saturating_sub(at) >= ANYBODYS_MS;
            let job = &live.entry.job;
            let lets_go = since_ms.is_some_and(|at| job.let_go || long_enough(at));
            if lets_go != job.let_go && job.shares.contains_key(GPU) {
                let mut entry = live.entry.clone();
                entry.job.let_go = lets_go;
                let (kind, text) = if lets_go {
                    ("share_free", LET_GO)
                } else {
                    (
                        "share_kept",
                        "what is still there is its own after all, so it keeps its share of the GPU",
                    )
                };
                let event = Event {
                    kind,
                    text: text.into(),
                };
                Self::save(&mut self.store, &self.clock, live, entry, event)?;
                self.dirty = true;
            }
            let note = if live.members == 0 {
                "a process that cannot be found still holds its lock"
            } else if live.entry.job.state.is_waiting() {
                "it can start when what its last run has left behind is gone, see left_alone"
            } else {
                "something that it has started is still running and is not stopped, see left_alone"
            };
            live.note = note.into();
            return Ok(false);
        }
        if let Some(last) = &live.entry.attempt {
            // It may have written a lot since somebody last looked.
            let _ = self.exec.shorten_log(id, last.n, self.rules.log_max_mb);
        }
        let mut entry = live.entry.clone();
        (entry.job.left_behind, entry.job.let_go) = (false, false);
        let event = Event {
            kind: "all_gone",
            text: format!(
                "what run {} had left behind is gone",
                entry.job.last_attempt
            ),
        };
        Self::save(&mut self.store, &self.clock, live, entry, event)?;
        live.note = "".into();
        live.used = Usage::default();
        live.anybodys_since_ms = None;
        self.procs.forget(id);
        self.dirty = true;
        Ok(true)
    }

    fn facts(live: &Live, boot: Boot, presence: &Presence, papers: &Papers, now_ms: u64) -> Facts {
        Facts {
            boot,
            lock_held: presence.lock_held,
            supervisor_alive: presence.supervisor.is_some(),
            members: presence.members.len(),
            left_alone: presence.left_alone.len(),
            strays: presence.strays.len(),
            had_members: live.had_members,
            start: match &papers.start {
                Paper::Missing => Paper::Missing,
                Paper::Unreadable => Paper::Unreadable,
                Paper::Read(_) => Paper::Read(()),
            },
            refused: papers.refused.is_some(),
            result: papers.result.clone(),
            voided: live.voided,
            // Whether it counts after a crash is decided when it matters.
            start_excused: live.excused || live.cut_off == Some(false),
            supervisor_failed: live.must_void,
            waited_ms: now_ms.saturating_sub(live.since_ms),
            leftover_ms: live.main_ended_ms.map_or(0, |t| now_ms.saturating_sub(t)),
        }
    }

    fn boot_of(&self, attempt: &Attempt) -> Boot {
        if attempt.boot_id == self.boot_id {
            Boot::Same
        } else {
            let clean = self.previous.last_clean.as_ref() == Some(&attempt.boot_id);
            Boot::Restarted { clean }
        }
    }

    /// Returns `None` if the job should be looked at again right away.
    fn follow(&mut self, id: JobId) -> Result<Option<Pace>, StoreError> {
        let live = &self.live[&id];
        let attempt = live.active().expect("called for an active run").clone();
        let boot = self.boot_of(&attempt);
        let n = attempt.n;

        // Processes first, files second. See `core::reconcile`.
        let never_began = live.never_began;
        let presence = if boot == Boot::Same && !never_began {
            match self.procs.look(id, n, live.supervisor.as_ref()) {
                Ok(presence) => presence,
                // Not being able to look is not the same as nobody being there.
                Err(_) => {
                    let now_ms = self.clock.elapsed_ms();
                    let live = self.live.get_mut(&id).expect("still there");
                    live.note = CANNOT_LOOK.into();
                    live.unclear_ms.get_or_insert(now_ms);
                    return Ok(Some(Pace::Second));
                }
            }
        } else {
            Presence::default()
        };
        let papers = if never_began {
            Ok(Papers {
                start: Paper::Missing,
                refused: None,
                result: Paper::Missing,
            })
        } else {
            self.exec.papers(id, n)
        };
        let now_ms = self.clock.elapsed_ms();
        let live = self.live.get_mut(&id).expect("still there");
        live.members = presence.members.len() + presence.left_alone.len();
        live.own = presence.members.len();
        live.left_alone.clone_from(&presence.left_alone);
        live.left_alone.extend_from_slice(&presence.strays);
        live.had_members |= live.members > 0;
        live.orphan = live.members > 0 && presence.supervisor.is_none();
        if live.members == 0 && presence.supervisor.is_none() {
            // It may have written a lot since somebody last looked.
            let _ = self.exec.shorten_log(id, n, self.rules.log_max_mb);
        }
        let papers = match papers {
            Ok(papers) => {
                live.unreadable_ms = None;
                papers
            }
            Err(_) => match self.without_papers(id, &attempt, &presence, now_ms) {
                Ok(papers) => papers,
                Err(pace) => return Ok(Some(pace)),
            },
        };
        let live = self.live.get_mut(&id).expect("still there");
        if live.supervisor.is_none()
            && let Paper::Read(paper) = &papers.start
            && paper.boot_id == self.boot_id
        {
            live.supervisor = Some(paper.supervisor.clone());
            // The first look did not know the supervisor, so look again.
            return Ok(None);
        }
        if live.main_ended_ms.is_none() && papers.result != Paper::Missing {
            live.main_ended_ms = Some(now_ms);
        }
        let mut facts = Self::facts(live, boot, &presence, &papers, now_ms);
        let mut step = decide(&live.entry.job, &attempt, &facts, &self.rules);
        if live.cut_off == Some(true)
            && matches!(&step, Step::Conclude(v) if v.count == Count::StartFailure)
        {
            // We did not survive starting it. Was that because of this job?
            let mut crashes = self.crashes.clone();
            facts.start_excused = !crashes.start_was_cut_off(id, secs(self.clock.wall_ms()));
            self.store.save_crashes(&crashes)?;
            self.crashes = crashes;
            step = decide(&live.entry.job, &attempt, &facts, &self.rules);
        } else if (live.vanished || live.no_launch.is_some())
            && matches!(&step, Step::Conclude(v) if v.count == Count::StartFailure)
        {
            // Its supervisor could not be told what to do, or did not live long
            // enough to say anything. Is that the fault of the job, or is it
            // the same for everybody?
            let mut crashes = self.crashes.clone();
            facts.start_excused = !crashes.start_left_no_trace(id, secs(self.clock.wall_ms()));
            self.store.save_crashes(&crashes)?;
            self.crashes = crashes;
            step = decide(&live.entry.job, &attempt, &facts, &self.rules);
        }
        live.note = note_text(&step).into();
        if step == Step::Watch(Note::Leftovers) && !presence.left_alone.is_empty() {
            live.note = "the main command has ended, but something that is not stopped is still running, see left_alone".into();
        }
        let unclear = step == Step::Unclear;
        live.unclear_ms = unclear.then(|| live.unclear_ms.unwrap_or(now_ms));
        let wall = self.clock.wall_ms();
        match step {
            Step::KeepWaiting => Ok(Some(Pace::Soon)),
            Step::Unclear => Ok(Some(Pace::Second)),
            Step::Watch(Note::ResultPending | Note::None) => {
                // The moment a job ends is worth noticing quickly.
                Ok(Some(if papers.result == Paper::Missing {
                    Pace::Second
                } else {
                    Pace::Soon
                }))
            }
            Step::Watch(_) => Ok(Some(Pace::Second)),
            Step::Void => {
                // Where nothing can be written, no supervisor can begin either.
                let is_late = facts.waited_ms >= self.rules.start_timeout_ms;
                if self.exec.withdraw(id).is_ok() || is_late && presence.is_empty() {
                    live.voided = true;
                    live.since_ms = now_ms;
                    return Ok(None);
                }
                Ok(Some(Pace::Second))
            }
            Step::Began => {
                let mut entry = live.entry.clone();
                let run = entry.attempt.as_mut().expect("active");
                let pid = live.supervisor.as_ref().map(|s| s.pid);
                state::began(&mut entry.job, run, pid, wall).map_err(illegal)?;
                if let Paper::Read(paper) = &papers.start {
                    // It took a moment until we have seen it.
                    run.started_at = Some(paper.started_at.min(wall));
                }
                let event = Event {
                    kind: "running",
                    text: format!("run {n}"),
                };
                let saved = Self::save(
                    &mut self.store,
                    &self.clock,
                    live,
                    entry.clone(),
                    event.clone(),
                );
                if let Err(error) = saved {
                    // It runs, whether that can be written down or not. If
                    // memory runs out, it can be stopped like the others.
                    live.entry = entry;
                    live.unsaved.get_or_insert(event);
                    self.failed(&error);
                }
                let live = self.live.get_mut(&id).expect("still there");
                if std::mem::take(&mut live.voided) {
                    // It had started after all; it is the current run again.
                    let _ = self.exec.restore(id, n);
                }
                live.must_void = false;
                self.no_start = None;
                if live.cut_off.take().is_none() && self.crashes.is_in_doubt() {
                    // Something has started, and we are still here.
                    self.crashes.start_worked();
                    if let Err(error) = self.store.save_crashes(&self.crashes) {
                        self.failed(&error);
                    }
                }
                Ok(None)
            }
            Step::KeepStopping => Ok(Some(self.keep_stopping(id, n, &presence))),
            Step::SweepLeftovers => {
                let grace_ms = u64::from(self.rules.stop_grace_secs) * 1000;
                Ok(Some(self.stop_directly(id, n, &presence, grace_ms, true)))
            }
            Step::Conclude(mut verdict) => {
                if let Some(why) = &live.no_launch {
                    verdict.reason = format!("{}: {why}", verdict.reason);
                }
                let mut entry = live.entry.clone();
                let run = entry.attempt.as_mut().expect("active");
                let asked = run.stop.is_some();
                let most_mb = self.rules.most_mb();
                state::conclude(&mut entry.job, run, &verdict, most_mb, now_ms, wall)
                    .map_err(illegal)?;
                let done = entry.job.state == State::Succeeded;
                let blocked = live.excused;
                let event = Event {
                    kind: verdict.state.as_str(),
                    text: format!("run {n}: {}", verdict.reason),
                };
                Self::save(&mut self.store, &self.clock, live, entry, event)?;
                self.ended.push((id, n));
                live.note = "".into();
                live.left_alone.clear();
                (live.members, live.own) = (0, 0);
                live.used = Usage::default();
                live.stopping_since_ms = None;
                self.dirty = true;
                if let Paper::Read(Ending::NoRoom { why }) = &papers.result {
                    self.no_start = Some(NoStart::no_room(now_ms, why));
                }
                if !asked && boot == Boot::Same && was_told(&papers.result) {
                    self.not_before_ms = now_ms + self.rules.after_signal_ms;
                }
                if verdict.phase == Phase::Void {
                    // What is wrong may be over in a moment, but not at once.
                    let again = live.entry.job.start_failures > 1;
                    live.not_before_ms = now_ms
                        + match (blocked, again) {
                            (true, _) => 5_000,
                            (false, true) => 10_000,
                            (false, false) => 1_000,
                        };
                }
                if verdict.left_behind {
                    // Says what it is and why it is not stopped.
                    self.all_gone(id)?;
                } else {
                    self.procs.forget(id);
                }
                if done {
                    self.exec.forget_environment(id);
                }
                Ok(Some(Pace::Soon))
            }
        }
    }

    /// The files of a run cannot be read. That may pass, so nothing is decided.
    /// But a request to stop must work even if it does not.
    fn without_papers(
        &mut self,
        id: JobId,
        attempt: &Attempt,
        presence: &Presence,
        now_ms: u64,
    ) -> Result<Papers, Pace> {
        let live = self.live.get_mut(&id).expect("still there");
        live.note = "its files cannot be read right now".into();
        let since_ms = *live.unreadable_ms.get_or_insert(now_ms);
        let stop = attempt
            .stop
            .as_ref()
            .filter(|_| attempt.phase == Phase::Running);
        let Some(stop) = stop else {
            return Err(Pace::Second);
        };
        if presence.lock_held || presence.supervisor.is_some() || live.members > 0 {
            return Err(self.keep_stopping(id, attempt.n, presence));
        }
        // Everything is gone, and whoever cancelled it does not need a result.
        if stop.why == StopWhy::Cancel
            && now_ms.saturating_sub(since_ms) >= self.rules.stuck_after_ms
        {
            return Ok(Papers {
                start: Paper::Unreadable,
                refused: None,
                result: Paper::Unreadable,
            });
        }
        Err(Pace::Second)
    }

    fn keep_stopping(&mut self, id: JobId, n: u32, presence: &Presence) -> Pace {
        let now_ms = self.clock.awake_ms();
        let live = self.live.get_mut(&id).expect("still there");
        let Some(stop) = live.active().and_then(|a| a.stop.clone()) else {
            return Pace::Soon;
        };
        let grace_ms = u64::from(stop.grace_secs) * 1000;
        if live.told_ms.is_none() {
            let order = StopOrder {
                grace_secs: stop.grace_secs,
                force: stop.force,
            };
            // Without the file the supervisor falls back to its own defaults.
            let _ = self.exec.write_stop(id, n, order);
        }
        let told_ms = *live.told_ms.get_or_insert(now_ms);
        if let Some(supervisor) = &presence.supervisor
            && !live.heard
        {
            let told = self.procs.signal(id, n, supervisor, libc::SIGTERM);
            live.heard = told.is_ok();
        }
        if !presence.left_alone.is_empty() {
            live.note = "something that may belong to it is still running and is not stopped, see left_alone; the job ends when that ends".into();
        } else if now_ms.saturating_sub(told_ms) >= self.rules.stuck_after_ms {
            live.note = "some processes have not exited yet".into();
        }
        // Normally the supervisor does the rest. Step in if it is gone, or if
        // it should have been done long ago.
        let late = now_ms.saturating_sub(told_ms) >= grace_ms + 5_000;
        if presence.supervisor.is_none() || late && (stop.force || !live.heard) {
            return self.stop_directly(id, n, presence, grace_ms, stop.force);
        }
        // One that was only asked may take hours, and nothing depends on it.
        if live.heard && !late {
            Pace::Soon
        } else {
            Pace::Second
        }
    }

    fn stop_directly(
        &mut self,
        id: JobId,
        n: u32,
        presence: &Presence,
        grace_ms: u64,
        force: bool,
    ) -> Pace {
        let now_ms = self.clock.awake_ms();
        let live = self.live.get_mut(&id).expect("still there");
        let told_ms = *live.told_ms.get_or_insert(now_ms);
        let terms = Terms {
            deadline_ms: told_ms + grace_ms,
            grace_ms,
            force,
        };
        let (members, creators) = (&presence.members, &presence.creators);
        for (who, act) in live.asked.next(members, creators, terms, now_ms) {
            let signal = match act {
                Act::Ask => libc::SIGTERM,
                Act::Kill => libc::SIGKILL,
            };
            let sent = self.procs.signal(id, n, &who, signal).is_ok();
            live.asked.done(&who, act, sent, now_ms);
        }
        // Looking at the whole machine is not free, so do not keep hurrying if
        // it takes long or if there is nobody that we may signal.
        let long = now_ms.saturating_sub(told_ms) >= self.rules.stuck_after_ms;
        if presence.members.is_empty() || long {
            Pace::Second
        } else {
            Pace::Soon
        }
    }

    /// What can be deleted by now. Nothing that anybody looks after here. For
    /// `upgraded_at` and `free_mb` see [`clean::Order::new`].
    pub fn to_clean(
        &self,
        upgraded_at: Option<i64>,
        free_mb: Option<u64>,
    ) -> Result<clean::Order, StoreError> {
        let mut ended = self.store.ended()?;
        ended.retain(|(id, _)| !self.live.contains_key(id));
        let now = self.clock.wall_ms();
        let order = clean::Order::new(ended, now, upgraded_at, free_mb, &self.rules);
        Ok(order)
    }

    /// Nothing is left of these jobs, so they need no line in the ledger.
    pub fn cleaned(&mut self, gone: &[JobId]) -> Result<(), StoreError> {
        self.catch_up()?;
        let old = self.clock.wall_ms() - i64::from(self.rules.keep_days) * clean::DAY_MS;
        let mut gone = gone.to_vec();
        gone.retain(|id| !self.live.contains_key(id));
        self.store.forget(&gone, old)
    }

    /// The ledger has turned out to be damaged. Then the only way is to start
    /// again and to put a new one together.
    pub fn is_broken(&self) -> Option<String> {
        self.store.is_broken()
    }

    /// Nobody has to be looked after from now on, so there is time for whatever
    /// the ledger has not taken yet. But not too much: macOS kills us in the end.
    pub fn shut_down(&mut self) -> Result<(), StoreError> {
        self.store.no_hurry(7_000);
        self.save_late();
        self.catch_up()?;
        self.store
            .record_clean_exit(&self.boot_id, self.clock.wall_ms())
    }
}

fn illegal(change: state::Illegal) -> StoreError {
    StoreError::Contradiction(format!(
        "refused to change a job from {} to {}",
        change.from.as_str(),
        change.to.as_str()
    ))
}

/// If something about a job contradicts itself, look at it again after this.
const FAULT_PAUSE_MS: u64 = 60_000;

/// The memory has to be looked at once a second. If writing takes long, the
/// others have their turn in the next round.
const ROUND_MS: u64 = 1_000;

/// What to say about a fault of our own that concerns only one job.
fn own_fault(crash: Box<dyn Any + Send>, survives: bool) -> String {
    if !survives {
        resume_unwind(crash);
    }
    let text = crash.downcast_ref::<String>().map(String::as_str);
    let text = text.or_else(|| crash.downcast_ref::<&str>().copied());
    let text = text.unwrap_or("it does not say which");
    format!("this program has a fault: {text}")
}

impl NoStart {
    /// How long it is worth a word.
    const LATELY_MS: u64 = 60_000;

    fn no_room(at_ms: u64, error: impl fmt::Display) -> Self {
        NoStart {
            at_ms,
            alarm: "no_processes",
            why: format!(
                "macOS has no room for another process, so nothing can be started; somebody may have started far too many ({error})"
            ),
        }
    }
}

fn was_told(result: &Paper<Ending>) -> bool {
    matches!(
        result,
        Paper::Read(
            Ending::StoppedBeforeStart
                | Ending::Exited {
                    after_stop: true,
                    ..
                }
                | Ending::Signalled {
                    after_stop: true,
                    ..
                }
                | Ending::Signalled {
                    signal: libc::SIGTERM,
                    ..
                }
        )
    )
}

/// Milliseconds since 1970 to seconds.
fn secs(wall_ms: i64) -> i64 {
    wall_ms.div_euclid(1_000)
}

/// How long a job that is over keeps its share of the GPU for something that
/// may just as well have come out of another job.
const ANYBODYS_MS: u64 = 60_000;

pub const LET_GO: &str =
    "nobody knows which job has started what is still there, so its share of the GPU is free again";

const CANNOT_LOOK: &str = "its processes cannot be looked up right now";

/// Whom the last run of a job has left behind, and why nobody stops them.
fn left_behind(job: &Job, there: &Presence, procs: &impl Processes) -> Vec<LeftAlone> {
    let why = if !job.can_stop {
        "the job is marked as not to be stopped, and so are its processes"
    } else if job.uses_gpu {
        "processes of jobs that use the GPU are not stopped"
    } else if there.left_alone.is_empty() {
        "it was asked to stop, and then forced to, but it is still there"
    } else {
        "something else that is left alone may depend on it"
    };
    let members = there.members.iter().map(|who| LeftAlone {
        ident: who.clone(),
        name: procs.name(who),
        why: why.to_owned(),
        came_with: None,
        may_be_anybodys: false,
    });
    let others = there.left_alone.iter().chain(&there.strays).cloned();
    members.chain(others).collect()
}

fn note_text(step: &Step) -> &'static str {
    match step {
        Step::Unclear => {
            "its lock is held, but it is not clear by whom; it will not be started again"
        }
        Step::Watch(Note::LostSupervisor) => {
            "its supervisor is gone, so its exit code will be lost"
        }
        Step::Watch(Note::ResultPending) => "the command has ended, its result is not saved yet",
        Step::Watch(Note::Leftovers) | Step::SweepLeftovers => {
            "the main command has ended, some of its child processes have not"
        }
        _ => "",
    }
}
