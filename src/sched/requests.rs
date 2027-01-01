//! What people and programs ask for.

use super::watch::MB;
use super::{
    Boot, Clock, ConfigFault, Entry, Event, Executor, JobId, LeftAlone, Line, Live, MemoryReader,
    Phase, Presence, Processes, Scheduler, State, StopWhy, Store, StoreError, illegal, secs,
};
use crate::core::admission::{Hold, Wait};
use crate::core::advice::check_kind;
use crate::core::gpu::Allowed;
use crate::core::model::{Job, Level, Stop};
use crate::core::pressure::Danger;
use crate::core::reconcile::by;
use crate::core::rules::Rules;
use crate::core::shares::{self, GPU, Shares};
use crate::core::state;
use crate::core::units::size;
use crate::ports::{Alarm, NewJob, Submitted};

/// Of those that wait and those that have finished, unless asked for more.
const SHOWN: usize = 20;
const MOST_SHOWN: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    NotFound,
    NotFinished,
    AlreadySucceeded,
    AlreadyFinished,
    RequestIdConflict(JobId),
    /// The job uses the GPU, or was submitted as not to be stopped.
    MayNotBeStopped,
    /// A run is still alive, so another one would be a second copy.
    StillRunning(u32),
    /// More than any job can have on this machine.
    TooLarge {
        need_mb: u64,
        most_mb: u64,
    },
    QueueFull(u32),
    BadValue(String),
    CannotSave(String),
    /// Nobody knows yet whether it has been saved.
    Slow,
}

impl From<StoreError> for Refusal {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Slow => Refusal::Slow,
            other => Refusal::CannotSave(other.to_string()),
        }
    }
}

/// A job as shown to people.
#[derive(Clone, Debug)]
pub struct View {
    pub entry: Entry,
    /// More about what it does or waits for right now.
    pub note: String,
    /// Whether we stop it when memory runs out.
    pub auto_stop: bool,
    /// After folders and by hand.
    pub level: Level,
    /// So many are in line before it.
    pub ahead: Option<usize>,
    /// So much memory is missing before it can start.
    pub short_mb: Option<u64>,
    /// Then other programs may have it. What the GPU may use is no matter of
    /// theirs.
    pub waits_for_memory: bool,
    /// The running jobs that it waits for.
    pub after: Vec<JobId>,
    pub waited_ms: Option<u64>,
    pub ran_ms: Option<u64>,
    /// What its processes use now, and whether all of them could be read.
    pub used_mb: Option<u64>,
    pub used_is_all: bool,
    pub members: usize,
    /// Processes of this job that are still there and are not stopped.
    pub left_alone: Vec<LeftAlone>,
    pub alarms: Vec<Alarm>,
    /// The answer to a request that has been sent before.
    pub is_known: bool,
}

#[derive(Clone, Debug)]
pub struct Overview {
    pub running: Vec<View>,
    /// First in line first.
    pub queued: Vec<View>,
    /// The last to end first.
    pub finished: Vec<View>,
    pub totals: Vec<(State, u64)>,
    /// Who has waited longest, for how long, and how many that came later have
    /// started meanwhile.
    pub longest: Option<(JobId, u64, u32)>,
    pub alarms: Vec<Alarm>,
}

/// So many characters of each command are part of a list.
const LISTED_COMMAND: usize = 300;

impl View {
    /// In a list of many, nobody needs a command of several pages.
    fn shorten(mut self) -> Self {
        let mut room = LISTED_COMMAND;
        let mut left_out = 0;
        let command = &mut self.entry.job.command;
        command.retain_mut(|part| {
            let length = part.chars().count();
            if length > room {
                let end = part.char_indices().nth(room).map_or(0, |(at, _)| at);
                part.truncate(end);
                left_out += length - room;
            }
            let kept = length.min(room);
            room -= kept;
            kept == length || kept > 0
        });
        if left_out > 0 {
            command.push(format!("... and {left_out} more characters"));
        }
        self
    }
}

#[derive(Clone, Debug)]
pub struct GpuState {
    pub slots: u32,
    pub why: String,
    /// All that have a share of it.
    pub running: usize,
    pub used_mb: u64,
    pub limit_mb: Option<u64>,
}

/// One kind of share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShareState {
    pub name: String,
    pub total: u32,
    pub taken: u64,
    pub by: Vec<JobId>,
}

#[derive(Clone, Debug)]
pub struct MachineState {
    pub total_mb: u64,
    pub reserve_mb: u64,
    pub available_mb: Option<u64>,
    pub danger: Option<Danger>,
    /// Why nothing at all may start right now.
    pub closed: Option<String>,
    pub disk_free_mb: Option<u64>,
    pub gpu: GpuState,
    pub shares: Vec<ShareState>,
    pub alarms: Vec<Alarm>,
}

/// Writes the files of a new job into its folder. Also gets the id of the
/// ledger.
pub type WriteJob = Box<dyn FnMut(JobId, &NewJob, &str) -> std::io::Result<()> + Send>;

/// What may come with a `retry`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Retry {
    /// The last run that whoever asks has seen. If there is a newer one, then
    /// somebody has been faster, and this is not another request.
    pub seen: Option<u32>,
    pub need_mb: Option<u64>,
    pub stop_mb: Option<u64>,
    /// Those that are to change. The others stay.
    pub shares: Shares,
}

impl<E: Executor, P: Processes, S: Store, C: Clock, M: MemoryReader> Scheduler<E, P, S, C, M> {
    pub fn submit(&mut self, new: NewJob, mut write_files: WriteJob) -> Result<View, Refusal> {
        self.catch_up()?;
        // Whoever asks again because the answer got lost has to hear the same,
        // even if the job would be refused by now.
        if let Some(known) = self.known(&new)? {
            return Ok(known);
        }
        let shares = self.complete(&new.sent_shares, new.uses_gpu);
        self.check(new.need_mb, new.stop_mb, new.can_stop, &shares)?;
        if let Some(Err(why)) = new.kind.as_deref().map(check_kind) {
            return Err(Refusal::BadValue(why));
        }
        let unfinished = self.live.values().filter(|l| !l.is_finished()).count();
        if unfinished >= self.rules.max_unfinished as usize {
            return Err(Refusal::QueueFull(self.rules.max_unfinished));
        }
        let now_ms = self.clock.elapsed_ms();
        let new = NewJob {
            shares,
            line: Line {
                number: self.last_line_no + 1,
                since_ms: now_ms,
                ..Line::default()
            },
            ..new
        };
        let ledger_id = self.store.ledger_id().to_owned();
        let write = {
            let new = new.clone();
            Box::new(move |id| write_files(id, &new, &ledger_id))
        };
        let accepted = self.store.submit(&new, self.clock.wall_ms(), write)?;
        let (Submitted::New(job) | Submitted::Known(job)) = accepted;
        let id = job.id;
        self.last_line_no = self.last_line_no.max(job.line.number);
        let entry = Entry { job, attempt: None };
        self.live.insert(id, Live::new(entry, now_ms));
        self.dirty = true;
        // So that the answer says at once what it waits for.
        self.refresh();
        self.look_ahead();
        self.view(id)
    }

    /// The job that this request has led to before, if it has.
    fn known(&self, new: &NewJob) -> Result<Option<View>, Refusal> {
        match self.store.by_request(&new.request_id)? {
            Some(known) if self.is_same(&known, new) => {
                let mut view = self.view(known.id)?;
                view.is_known = true;
                Ok(Some(view))
            }
            Some(known) => Err(Refusal::RequestIdConflict(known.id)),
            None => Ok(None),
        }
    }

    /// The folder of this request cannot be found. It may still have been
    /// there when the same request came for the first time.
    pub fn submit_without_folder(&self, mut new: NewJob) -> Result<View, Refusal> {
        let cwd = new.cwd.clone();
        if let Some(known) = self.store.by_request(&new.request_id)? {
            // Links in the path cannot be followed any more, so this counts as
            // the same.
            new.cwd = known.cwd;
        }
        let gone = || Refusal::BadValue(format!("no such folder: {cwd}"));
        self.known(&new)?.ok_or_else(gone)
    }

    fn complete(&self, sent: &Shares, uses_gpu: bool) -> Shares {
        shares::complete(sent, uses_gpu, self.rules.gpu_share_default)
    }

    /// The environment, the kind and `remind_after` do not count: they may
    /// differ when a request is sent again.
    fn is_same(&self, job: &Job, new: &NewJob) -> bool {
        job.command == new.command
            && job.cwd == new.cwd
            && job.sent_need_mb == new.need_mb
            && job.sent_stop_mb == new.stop_mb
            && job.level == new.level
            && job.can_stop == new.can_stop
            && job.uses_gpu == new.uses_gpu
            && self.complete(&job.sent_shares, job.uses_gpu)
                == self.complete(&new.sent_shares, new.uses_gpu)
    }

    fn check(
        &self,
        need_mb: u64,
        stop_mb: Option<u64>,
        can_stop: bool,
        shares: &Shares,
    ) -> Result<(), Refusal> {
        let most_mb = self.rules.most_mb();
        if need_mb == 0 {
            return Err(Refusal::BadValue("the memory must be more than 0".into()));
        }
        if need_mb > most_mb {
            return Err(Refusal::TooLarge { need_mb, most_mb });
        }
        if stop_mb.is_some_and(|most| most < need_mb) {
            return Err(Refusal::BadValue(
                "the limit must not be below the memory that the job asks for".into(),
            ));
        }
        if stop_mb.is_some() && !can_stop {
            return Err(Refusal::BadValue(
                "a job that must not be stopped cannot have a limit at which it is stopped".into(),
            ));
        }
        if let Some((name, _)) = shares.iter().find(|&(_, &wants)| wants == 0) {
            return Err(Refusal::BadValue(format!(
                "the share of `{name}` must be at least 1"
            )));
        }
        match shares::never_fits(shares, &self.rules.shares) {
            Some(_) if self.are_settings_missing() => Err(Refusal::BadValue(
                "the settings could not be read, so nobody knows whether these shares exist; `reload` has to succeed first".into(),
            )),
            Some(why) => Err(Refusal::BadValue(why)),
            None => Ok(()),
        }
    }

    pub fn view(&self, id: JobId) -> Result<View, Refusal> {
        match self.live.get(&id) {
            Some(live) => Ok(self.view_live(live)),
            None => match self.store.entry(id)? {
                Some(entry) => Ok(self.view_entry(entry)),
                None => Err(Refusal::NotFound),
            },
        }
    }

    fn view_entry(&self, entry: Entry) -> View {
        let job = &entry.job;
        View {
            level: self.rules.level(job.level, job.level_set, &job.cwd),
            auto_stop: self.rules.may_stop(job),
            alarms: self.alarms_of(job.id),
            entry,
            note: String::new(),
            ahead: None,
            short_mb: None,
            waits_for_memory: false,
            after: Vec::new(),
            waited_ms: None,
            ran_ms: None,
            used_mb: None,
            used_is_all: true,
            members: 0,
            left_alone: Vec::new(),
            is_known: false,
        }
    }

    fn view_live(&self, live: &Live) -> View {
        let now_ms = self.clock.elapsed_ms();
        let mut view = self.view_entry(live.entry.clone());
        view.note = live.note.to_string();
        view.members = live.members;
        view.left_alone.clone_from(&live.left_alone);
        if live.is_waiting() {
            view.waited_ms = Some(now_ms.saturating_sub(live.entry.job.line.since_ms));
            view.ahead = live.ahead;
            view.after.clone_from(&live.after);
            view.short_mb = live.waits.iter().find_map(|wait| match wait {
                Wait::Memory { short_mb, .. } | Wait::GpuMemory { short_mb } => Some(*short_mb),
                _ => None,
            });
            let for_memory = |wait: &Wait| matches!(wait, Wait::Memory { .. });
            view.waits_for_memory = live.waits.iter().any(for_memory);
            if view.note.is_empty() {
                view.note = match &self.closed {
                    Some(closed) => closed.to_string(),
                    None => {
                        let all: Vec<_> = live.waits.iter().map(|w| self.wait_text(w)).collect();
                        all.join("; ")
                    }
                };
            }
        }
        if let Some(run) = live.active() {
            view.used_mb = Some(live.used.mb);
            view.used_is_all = live.used.complete;
            if run.phase == Phase::Running && self.boot_of(run) == Boot::Same {
                view.ran_ms = Some(now_ms.saturating_sub(run.began_ms));
            }
        }
        view
    }

    fn gpu_closed_text(&self) -> String {
        match self.stuck_on_gpu() {
            Some(id) => format!("no GPU job starts until job {id} has stopped at last"),
            None => format!(
                "no GPU job starts until somebody runs `{} gpu-resume`",
                crate::name::NAME
            ),
        }
    }

    /// Such as `job 12` or `jobs 12, 15`. Whoever is over and still counts gets
    /// that said.
    fn jobs_text(&self, jobs: &[JobId]) -> String {
        let show = |id: &JobId| {
            let live = self.live.get(id);
            let is_over = live.is_some_and(|l| l.active().is_none());
            if is_over {
                format!("{id}, which is over, but something of it is still there")
            } else {
                id.to_string()
            }
        };
        let all: Vec<_> = jobs.iter().map(show).collect();
        let word = if jobs.len() == 1 { "job" } else { "jobs" };
        format!("{word} {}", all.join(", "))
    }

    fn wait_text(&self, wait: &Wait) -> String {
        match wait {
            Wait::Hold(hold) => hold_text(*hold),
            Wait::Memory { short_mb, outside } => {
                let outside = if *outside {
                    ", and other programs use so much that it would not even fit alone"
                } else {
                    ""
                };
                format!("{} of memory are missing{outside}", size(*short_mb))
            }
            Wait::GpuClosed => self.gpu_closed_text(),
            Wait::GpuUnknown => "macOS has not said yet how much memory GPU jobs may use".into(),
            Wait::GpuSlots { slots: 1, by } => format!(
                "only one job may be on the GPU at a time ({})",
                self.jobs_text(by)
            ),
            Wait::GpuSlots { slots, by } => format!(
                "{} jobs are on the GPU already, and the limit is {slots} ({})",
                by.len(),
                self.jobs_text(by)
            ),
            Wait::GpuMemory { short_mb } => {
                format!("GPU jobs together would use {} too much", size(*short_mb))
            }
            Wait::Share {
                name,
                wants,
                taken,
                by,
                total,
            } => {
                let what = if name == GPU {
                    "the GPU share is not enough".to_owned()
                } else {
                    format!("the share of `{name}` is not enough")
                };
                let by = if by.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", self.jobs_text(by))
                };
                format!("{what}: it takes {wants}, and {taken} of {total} are taken{by}")
            }
            Wait::KeptFree { for_job } => {
                format!("room is kept free for job {for_job}, which has waited for long")
            }
        }
    }

    fn alarms_of(&self, id: JobId) -> Vec<Alarm> {
        let mine = self.alarms.iter().filter(|a| a.job == Some(id));
        mine.cloned().collect()
    }

    /// All that run, and the first or last few of the others. With a state,
    /// only the jobs in that state.
    pub fn list(
        &mut self,
        state: Option<State>,
        limit: Option<usize>,
    ) -> Result<Overview, Refusal> {
        self.refresh();
        let limit = limit.unwrap_or(SHOWN).min(MOST_SHOWN);
        let wanted = |l: &&Live| state.is_none_or(|s| s == l.entry.job.state);
        let live = || self.live.values().filter(|l| !l.is_finished());
        let running = live().filter(|l| l.active().is_some()).filter(wanted);
        let mut queued: Vec<&Live> = self.waiting().filter(wanted).collect();
        queued.sort_by_key(|l| (l.ahead.unwrap_or(usize::MAX), l.entry.job.id));
        let finished = match state {
            Some(s) if !s.is_finished() => Vec::new(),
            _ => self
                .store
                .finished(state, u32::try_from(limit).unwrap_or(u32::MAX))?,
        };
        let now_ms = self.clock.elapsed_ms();
        let longest = self
            .waiting()
            .map(|l| {
                let line = &l.entry.job.line;
                let waited_ms = now_ms.saturating_sub(line.since_ms);
                (l.entry.job.id, waited_ms, line.passed_over)
            })
            .max_by_key(|&(id, waited_ms, _)| (waited_ms, std::cmp::Reverse(id)));
        Ok(Overview {
            running: running.map(|l| self.view_live(l).shorten()).collect(),
            queued: queued
                .into_iter()
                .take(limit)
                .map(|l| self.view_live(l).shorten())
                .collect(),
            finished: finished
                .into_iter()
                .map(|e| match self.live.get(&e.job.id) {
                    Some(live) => self.view_live(live),
                    None => self.view_entry(e),
                })
                .map(View::shorten)
                .collect(),
            totals: self.store.totals()?,
            longest,
            alarms: self.alarms_now(),
        })
    }

    pub fn machine(&mut self) -> MachineState {
        self.refresh();
        let allowed = self.book.allowed(secs(self.clock.wall_ms()), &self.rules);
        let (slots, why) = match allowed {
            Allowed::Held => (0, "the machine has restarted unexpectedly too often".into()),
            Allowed::OneForNow { .. } => (
                1,
                "the machine has restarted unexpectedly less than a day ago".into(),
            ),
            Allowed::Slots(n) if self.rules.gpu_slots.is_some() => {
                (n, "that is what the configuration says".into())
            }
            Allowed::Slots(n) if self.book.has_learned() => (
                n,
                "with more than that, the machine has restarted unexpectedly".into(),
            ),
            Allowed::Slots(n) => (n, "that is the usual limit".into()),
        };
        let (slots, why) = if self.gpu_system_mb.is_none() {
            (
                0,
                "macOS is being asked how much memory the GPU may use".into(),
            )
        } else if let Some(stuck) = self.stuck_on_gpu() {
            (0, format!("job {stuck} was asked to stop and does not"))
        } else if slots > 1 && self.gpu_limit_mb().is_none() {
            (
                1,
                "macOS has not said how much memory the GPU may use".into(),
            )
        } else {
            (slots, why)
        };
        let shares = self.shares_now();
        let on_gpu = shares.iter().find(|share| share.name == GPU);
        MachineState {
            total_mb: self.rules.total_mb,
            reserve_mb: self.rules.reserve_mb,
            available_mb: self.last.map(|m| m.available / MB),
            danger: self.gauge.danger(),
            closed: self
                .waiting()
                .next()
                .and(self.closed.as_ref())
                .map(ToString::to_string),
            disk_free_mb: self.disk_free_mb,
            gpu: GpuState {
                slots,
                why,
                running: on_gpu.map_or(0, |share| share.by.len()),
                used_mb: self.gpu_used_mb(),
                limit_mb: self.gpu_limit_mb(),
            },
            shares,
            alarms: self.alarms_now(),
        }
    }

    /// Who has which shares, in the same way as `look_ahead` counts them.
    fn shares_now(&self) -> Vec<ShareState> {
        let left_behind = self.gpu_left_behind();
        let state = |(name, &total): (&String, &u32)| {
            let there = self.live.iter();
            let there = there.filter(|(_, l)| l.is_there() || l.is_ending());
            let there = there.filter_map(|(&id, l)| Some((id, *l.entry.job.shares.get(name)?)));
            let left = left_behind.iter().copied().filter(|_| name == GPU);
            let mut by: Vec<(JobId, u32)> = there.chain(left).collect();
            by.sort_unstable();
            ShareState {
                name: name.clone(),
                total,
                taken: by.iter().map(|&(_, share)| u64::from(share)).sum(),
                by: by.into_iter().map(|(id, _)| id).collect(),
            }
        };
        self.rules.shares.iter().map(state).collect()
    }

    pub fn cancel(&mut self, id: JobId, who: &str, force: bool) -> Result<View, Refusal> {
        self.request_stop(id, StopWhy::Cancel, who, force, self.rules.stop_grace_secs)
    }

    /// Stop a running job as if memory had run out. Only for tests.
    pub fn stop_for_memory(&mut self, id: JobId) -> Result<View, Refusal> {
        let grace_secs = self.rules.stop_grace_secs;
        self.request_stop(id, StopWhy::Memory, "the scheduler", false, grace_secs)
    }

    pub(super) fn request_stop(
        &mut self,
        id: JobId,
        why: StopWhy,
        who: &str,
        force: bool,
        grace_secs: u32,
    ) -> Result<View, Refusal> {
        if why == StopWhy::Cancel {
            self.catch_up()?;
        }
        let (now_ms, wall) = (self.clock.elapsed_ms(), self.clock.wall_ms());
        let Some(live) = self.live.get_mut(&id) else {
            return self.view(id);
        };
        if why == StopWhy::Memory && !self.rules.may_stop(&live.entry.job) {
            return Err(Refusal::MayNotBeStopped);
        }
        let mut entry = live.entry.clone();
        if live.active().is_none() {
            if why != StopWhy::Cancel || !entry.job.state.is_waiting() {
                return self.view(id);
            }
            let reason = format!("cancelled {}", by(who));
            state::end_waiting(&mut entry.job, State::Cancelled, reason, wall)
                .map_err(|e| Refusal::CannotSave(illegal(e).to_string()))?;
            let event = Event {
                kind: "cancelled",
                text: format!("{}, while waiting", by(who)),
            };
            Self::save(&mut self.store, &self.clock, live, entry, event)?;
            self.dirty = true;
            return self.view(id);
        }
        let is_over = live
            .active()
            .is_some_and(|a| a.stop.is_some() || a.boot_id != self.boot_id);
        if why != StopWhy::Cancel && is_over {
            // It is stopping already, and nobody insists. Or a restart of the
            // machine has ended it, and that must not be covered up.
            return self.view(id);
        }
        // Whoever uses the GPU is only killed if somebody insists. And whoever
        // is over its own limit has done nothing that would justify it.
        let force = force || !entry.job.uses_gpu && why != StopWhy::OverLimit;
        let run = entry.attempt.as_mut().expect("active");
        let stop = Stop {
            why,
            who: who.to_owned(),
            force,
            grace_secs,
            numbers: format!(
                "it used {} and had asked for {}; {} were available",
                size(live.used.mb),
                size(run.asked_mb),
                size(self.last.map_or(0, |m| m.available / MB))
            ),
            asked_at: wall,
            done_at: None,
        };
        let event = Event {
            kind: "stopping",
            text: format!(
                "run {}: {} {}; {}",
                run.n,
                why.as_str(),
                by(who),
                stop.numbers
            ),
        };
        let before = run.stop.clone();
        state::request_stop(&mut entry.job, run, stop, wall)
            .map_err(|e| Refusal::CannotSave(illegal(e).to_string()))?;
        if run.stop == before {
            return self.view(id);
        }
        let job = entry.clone();
        if let Err(error) = Self::save(&mut self.store, &self.clock, live, entry, event.clone()) {
            let danger = self.gauge.danger() >= Some(Danger::Red);
            if why == StopWhy::Cancel || why == StopWhy::OverLimit && !danger {
                return Err(error.into());
            }
            // The machine cannot wait until there is room on the disk. Should
            // we die before this is written, it counts as an interruption.
            live.entry = job;
            live.unsaved = Some(event);
            self.trouble = Some(error.to_string());
        }
        live.tell_again();
        // Whatever has gone wrong with it before, it has to hear this now.
        live.fault = None;
        live.stopping_since_ms.get_or_insert(now_ms);
        self.view(id)
    }

    pub fn retry(&mut self, id: JobId, wish: Retry) -> Result<View, Refusal> {
        self.catch_up()?;
        let mut entry = match self.live.get(&id) {
            Some(live) => live.entry.clone(),
            None => self.store.entry(id)?.ok_or(Refusal::NotFound)?,
        };
        let job = &mut entry.job;
        if let Some(seen) = wish.seen {
            let newer = job.last_attempt > seen;
            if newer || job.last_attempt == seen && job.state.is_waiting() {
                return self.view(id);
            }
        }
        let need_mb = wish.need_mb.unwrap_or(job.need_mb);
        let stop_mb = wish.stop_mb.or(job.stop_mb);
        let mut shares = job.shares.clone();
        if job.state.is_finished() && job.state != State::Succeeded {
            shares = self.other_shares(job, wish.shares)?;
            self.check(need_mb, stop_mb, job.can_stop, &shares)?;
        }
        (job.need_mb, job.stop_mb, job.shares) = (need_mb, stop_mb, shares);
        let (peak_mb, asked_mb) = (entry.attempt.as_ref().map_or(0, |a| a.peak_mb), job.ask_mb);
        let (now_ms, wall) = (self.clock.elapsed_ms(), self.clock.wall_ms());
        let number = self.last_line_no + 1;
        state::retry(job, number, peak_mb, self.rules.most_mb(), now_ms, wall).map_err(|why| {
            match why {
                state::RetryRefused::NotFinished => Refusal::NotFinished,
                state::RetryRefused::AlreadySucceeded => Refusal::AlreadySucceeded,
            }
        })?;
        if wish.need_mb.is_none() {
            // What an earlier run has shown is still true.
            job.ask_mb = job.ask_mb.max(asked_mb.min(self.rules.most_mb()));
        }
        let takes = if job.shares.is_empty() {
            String::new()
        } else {
            format!(", takes {}", shares::show(&job.shares))
        };
        let event = Event {
            kind: "retry",
            text: format!("asks for {}{takes}", size(job.ask_mb)),
        };
        self.store.save(&entry, Some(&event), wall)?;
        self.exec.note_retry(id);
        self.last_line_no = number;
        // What is still there does not get more time because of this.
        let anybodys_since_ms = self.live.get(&id).and_then(|l| l.anybodys_since_ms);
        let live = Live {
            anybodys_since_ms,
            ..Live::new(entry, now_ms)
        };
        self.live.insert(id, live);
        self.dirty = true;
        self.refresh();
        self.look_ahead();
        self.view(id)
    }

    /// What the job takes in its next run. Nothing (0) takes a share away.
    fn other_shares(&self, job: &Job, wish: Shares) -> Result<Shares, Refusal> {
        let mut shares = job.shares.clone();
        for (name, wants) in wish {
            if wants > 0 || job.uses_gpu && name == GPU {
                shares.insert(name, wants);
            } else if shares.remove(&name).is_none() {
                let why = format!("the job takes no share of `{name}`");
                return Err(Refusal::BadValue(why));
            }
        }
        if job.left_behind && shares.get(GPU) != job.shares.get(GPU) {
            let why = "its share of the GPU cannot change as long as something of its last run is still there, see left_alone";
            return Err(Refusal::BadValue(why.into()));
        }
        let is_gone =
            |name: &&String| !self.rules.shares.contains_key(*name) && !self.are_settings_missing();
        if let Some(name) = job
            .shares
            .keys()
            .filter(|n| shares.contains_key(*n))
            .find(is_gone)
        {
            return Err(Refusal::BadValue(format!(
                "there is no share `{name}` in the settings any more; say {name}=0 to run the job without it"
            )));
        }
        Ok(shares)
    }

    /// Insist on a new run: withdraw the present one, then check whether
    /// anything of it is alive. If so, it stays and no second copy starts.
    /// This is `retry` without the polite check first, so that tests can lean
    /// on the guard behind it.
    pub fn rerun(&mut self, id: JobId) -> Result<View, Refusal> {
        self.catch_up()?;
        let Some(live) = self.live.get(&id) else {
            return self.retry(id, Retry::default());
        };
        let Some(attempt) = live.active().cloned() else {
            return if live.is_finished() {
                self.retry(id, Retry::default())
            } else {
                self.view(id)
            };
        };
        let cannot = |e: std::io::Error| Refusal::CannotSave(e.to_string());
        self.exec.withdraw(id).map_err(cannot)?;
        if attempt.phase == Phase::Starting {
            let live = self.live.get_mut(&id).expect("still there");
            live.must_void = true;
            return self.view(id);
        }
        let presence = if self.boot_of(&attempt) == Boot::Same {
            self.procs
                .look(id, attempt.n, live.supervisor.as_ref())
                .map_err(cannot)?
        } else {
            Presence::default()
        };
        if !presence.is_empty() {
            self.exec.restore(id, attempt.n).map_err(cannot)?;
            return Err(Refusal::StillRunning(attempt.n));
        }
        // It is gone. The next look settles how it ended and what comes next.
        self.view(id)
    }

    /// Set the level by hand. From then on folders do not count for this job.
    pub fn set_level(&mut self, id: JobId, level: Level, who: &str) -> Result<View, Refusal> {
        self.catch_up()?;
        let Some(live) = self.live.get_mut(&id).filter(|l| !l.is_finished()) else {
            self.view(id)?;
            return Err(Refusal::AlreadyFinished);
        };
        if live.entry.job.level_set != Some(level) {
            let mut entry = live.entry.clone();
            entry.job.level_set = Some(level);
            let event = Event {
                kind: "level",
                text: format!("set to {}, {}", level.as_str(), by(who)),
            };
            Self::save(&mut self.store, &self.clock, live, entry, event)?;
            self.dirty = true;
            self.look_ahead();
        }
        self.view(id)
    }

    /// Use other numbers from now on. Jobs that run are not asked again.
    pub fn set_rules(&mut self, rules: Rules, fault: Option<ConfigFault>) {
        self.store.set_patience(rules.ledger_wait_ms);
        self.rules = rules;
        self.config_fault = fault;
        self.dirty = true;
        self.send_away_who_never_fits();
    }

    /// The configuration in force is still the old one, but something about it
    /// has to be said, or no longer.
    pub fn set_config_fault(&mut self, fault: Option<ConfigFault>) {
        self.config_fault = fault;
        self.dirty = true;
    }

    pub fn rules(&self) -> &Rules {
        &self.rules
    }

    /// What macOS says how much memory the GPU may use.
    pub fn set_gpu_limit(&mut self, system_mb: Option<u64>) {
        self.gpu_system_mb = Some(system_mb);
        self.dirty = true;
    }

    /// Let GPU jobs start again after the machine has restarted unexpectedly.
    /// `forget`: that was not the fault of the jobs.
    pub fn gpu_resume(&mut self, forget: bool, who: &str) -> Result<bool, Refusal> {
        self.catch_up()?;
        let mut book = self.book.clone();
        if !book.resume(forget) {
            return Ok(false);
        }
        let event = Event {
            kind: "gpu_resume",
            text: format!(
                "{}{}",
                by(who),
                if forget {
                    "; what has happened is forgotten"
                } else {
                    ""
                }
            ),
        };
        let wall = self.clock.wall_ms();
        self.store.save_book(&book, Some(&event), wall)?;
        self.book_saved = book.clone();
        self.book = book;
        self.dirty = true;
        Ok(true)
    }
}

fn hold_text(hold: Hold) -> String {
    match hold {
        Hold::LeftBehind => "it can start when what its last run has left behind is gone".into(),
        Hold::Backoff => "it could not be started and is tried again soon".into(),
        Hold::Tried => {
            "it could not be started, and neither could another one, so others are tried first"
                .into()
        }
        Hold::Calm { left_ms } => format!(
            "it was stopped twice because memory ran out, so the machine has to be calm for another {} seconds",
            left_ms.div_ceil(1_000)
        ),
    }
}
