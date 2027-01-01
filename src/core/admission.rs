//! Whether a job may start now. These are the limits that no order can get
//! around: `order` says who is asked first, and nothing more.
//!
//! A job takes memory, and it may take shares. The GPU is one share like the
//! others, except that the number of jobs on it and their memory are limited as
//! well. Whoever has waited long gets what it needs kept free: all of its shares
//! first, and memory as soon as it has those. Both stay until it starts.
//! Keeping only what is short at the moment would not do: whoever needs two
//! things would lose the one while it waits for the other, again and again.

use std::collections::{BTreeMap, BTreeSet};

use super::model::JobId;
use super::order::{Facts, key};
use super::rules::Rules;
use super::shares::{GPU, Shares};

#[derive(Clone, Debug)]
pub struct Waiting {
    pub facts: Facts,
    /// Something about the job itself keeps it from starting.
    pub hold: Option<Hold>,
    /// Since when memory, or its shares, have been kept free for it.
    pub mem_kept_ms: Option<u64>,
    pub shares_kept_ms: Option<u64>,
    /// For how long other programs have kept it out, without a break.
    pub outside_ms: u64,
}

impl Waiting {
    fn share(&self, name: &str) -> Option<i64> {
        self.facts.shares.get(name).copied().map(i64::from)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// Something of its last run is still there.
    LeftBehind,
    /// It has just failed to start.
    Backoff,
    /// Different jobs have failed to start, and others have not been tried yet.
    Tried,
    /// It has been stopped twice, so the machine has to be calm for longer.
    /// This is not waiting for memory, so it does not count as such.
    Calm { left_ms: u64 },
}

/// A job that has been started and has not ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Active {
    pub id: JobId,
    /// Whether its memory counts as memory of the GPU.
    pub uses_gpu: bool,
    pub shares: Shares,
    /// What is set aside for it.
    pub held_mb: u64,
    /// What it really uses.
    pub used_mb: u64,
    pub started_ms: u64,
    /// It should have stopped long ago. Nobody knows whether it ever will.
    pub stuck: bool,
}

impl Active {
    fn takes_mb(&self) -> i64 {
        signed(self.held_mb.max(self.used_mb))
    }

    fn share(&self, name: &str) -> Option<i64> {
        self.shares.get(name).copied().map(i64::from)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpu {
    /// So many jobs at a time, whatever their shares.
    pub slots: u32,
    /// `None`: macOS does not say how much there is.
    pub limit_mb: Option<u64>,
    /// No GPU job may start at all, until somebody does something about it.
    pub closed: bool,
    /// macOS has not answered yet how much memory there is. That takes a moment
    /// after the start of the scheduler. No GPU job starts before, but whoever
    /// something is kept free for does not lose it.
    pub unknown: bool,
    /// What processes still use that finished GPU jobs have left behind.
    pub left_behind_mb: u64,
    /// Those jobs, and the shares that they still take. Other kinds of shares
    /// are given back when a job is over.
    pub left_behind: Vec<(JobId, u32)>,
}

/// What other programs use goes up and down. If they take a little too much for a
/// moment, that is no reason to give away what was kept free for so long.
const OUTSIDE_PATIENCE_MS: u64 = 300_000;

/// Less than this, left behind by a GPU job, is a helper and not a model.
const HELPER_MB: u64 = 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    Hold(Hold),
    Memory {
        short_mb: u64,
        /// Even without any of our own jobs it would not fit: other programs
        /// have the memory.
        outside: bool,
    },
    GpuClosed,
    /// It is not known yet how much memory there is.
    GpuUnknown,
    /// So many are allowed, and these are there.
    GpuSlots {
        slots: u32,
        by: Vec<JobId>,
    },
    GpuMemory {
        short_mb: u64,
    },
    Share {
        name: String,
        wants: u32,
        taken: u64,
        by: Vec<JobId>,
        total: u32,
    },
    /// It would fit, but then a job that has waited long would wait longer.
    KeptFree {
        for_job: JobId,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The one job to start now. After that, look again.
    pub start: Option<JobId>,
    /// Those that it passes: they came earlier, and it uses something that they
    /// lack.
    pub passes: Vec<JobId>,
    /// For whom memory is kept free from now on, and for whom shares are. Each
    /// kind of share is only kept for one job.
    pub mem_for: Option<JobId>,
    pub shares_for: BTreeSet<JobId>,
    /// The jobs that each of those has to wait for, as things are.
    pub after: BTreeMap<JobId, BTreeSet<JobId>>,
    /// All that wait, first in line first, and everything that they wait for.
    /// Nothing means that it could start.
    pub line: Vec<(JobId, Vec<Wait>)>,
}

fn signed(mb: u64) -> i64 {
    i64::try_from(mb).unwrap_or(i64::MAX / 1024)
}

fn unsigned(mb: i64) -> u64 {
    u64::try_from(mb).unwrap_or(0)
}

/// Something is kept free for one job. On the GPU three amounts have limits:
/// jobs, their shares, and their memory.
struct Kept {
    /// Index in line.
    at: usize,
    id: JobId,
    limits: Vec<(Amount, Limit)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Amount {
    Jobs,
    Share,
    Memory,
}

struct Limit {
    all: i64,
    /// What the job that waits needs.
    wants: i64,
    /// Those that ran already when we began to keep something free.
    old: Group,
    new: Group,
    /// Those of the new ones that are too big to run next to it at all. Somebody
    /// who goes first has started them. It has to wait for them in any case.
    too_big: Group,
}

/// Some jobs, and what they take together.
#[derive(Default)]
struct Group {
    sum: i64,
    ids: Vec<JobId>,
}

impl Group {
    fn add(&mut self, id: JobId, much: i64) {
        self.sum += much;
        self.ids.push(id);
    }
}

impl Limit {
    /// If it fits next to the old ones, it waits only for the new ones. If not,
    /// it waits for the old ones anyway.
    fn fits_with_old(&self) -> bool {
        self.wants + self.old.sum <= self.all
    }

    /// Who is in the way?
    fn waits_for(&self) -> impl Iterator<Item = &JobId> {
        let others = if !self.fits_with_old() {
            &self.old.ids[..]
        } else if self.leaves_room_for(0) {
            &[]
        } else {
            &self.new.ids[..]
        };
        others.iter().chain(&self.too_big.ids)
    }

    /// May someone who takes `more` start without making the wait longer?
    fn leaves_room_for(&self, more: i64) -> bool {
        // While it waits for the old ones, the new ones may use their room.
        let old = if self.fits_with_old() {
            self.old.sum
        } else {
            0
        };
        self.wants + old + self.new.sum + more <= self.all
    }
}

fn limit<'a>(
    all: i64,
    wants: i64,
    since_ms: u64,
    active: impl Iterator<Item = &'a Active>,
    takes: impl Fn(&Active) -> Option<i64>,
) -> Limit {
    let (mut old, mut new, mut too_big) = <(Group, Group, Group)>::default();
    for job in active {
        let Some(much) = takes(job) else {
            continue;
        };
        let part = if job.started_ms < since_ms {
            &mut old
        } else if wants + much <= all {
            &mut new
        } else {
            &mut too_big
        };
        part.add(job.id, much);
    }
    Limit {
        all,
        wants,
        old,
        new,
        too_big,
    }
}

/// The next job to start, if any. Never relies on anything from earlier calls
/// except what is in the arguments.
pub fn plan(
    now_ms: u64,
    available_mb: u64,
    waiting: &[Waiting],
    active: &[Active],
    gpu: &Gpu,
    rules: &Rules,
) -> Plan {
    let mut line: Vec<&Waiting> = waiting.iter().collect();
    line.sort_by_cached_key(|w| key(&w.facts, &rules.order));

    let free = signed(available_mb) - signed(rules.reserve_mb);
    // What they have asked for and do not use yet is already spoken for.
    let promised: i64 = active
        .iter()
        .map(|a| signed(a.held_mb.saturating_sub(a.used_mb)))
        .sum();
    let room = free - promised;
    // Everything that jobs could have, if the present ones ended. Those that
    // cannot be stopped may never end.
    let going = || active.iter().filter(|a| !a.stuck);
    let all = room + going().map(Active::takes_mb).sum::<i64>();
    let stuck: i64 = active
        .iter()
        .filter(|a| a.stuck)
        .map(Active::takes_mb)
        .sum();

    let needs = |w: &Waiting| {
        // Rather without the margin than never again: it has been running
        // before next to the same other programs. And not with a part of it, or
        // it would have to wait until not even a tiny job runs beside it.
        let whole = signed(w.facts.need_mb);
        if whole <= all + stuck {
            whole
        } else {
            whole.min(signed(w.facts.least_mb))
        }
    };
    let short_of_memory: Vec<bool> = line.iter().map(|w| needs(w) > room).collect();

    let shares = Taken { active, gpu, rules };
    // Nobody knows what one that does not stop is still doing with it.
    let closed = gpu.closed || active.iter().any(|a| a.uses_gpu && a.stuck);
    // What keeps each from getting its shares, by kind, apart from what is
    // kept free for others.
    let short_of: Vec<BTreeMap<&str, Vec<Wait>>> = line
        .iter()
        .map(|w| {
            let mut short = BTreeMap::new();
            for (name, &wants) in &w.facts.shares {
                let waits = if name != GPU {
                    shares.why_not(name, wants).into_iter().collect()
                } else if closed {
                    vec![Wait::GpuClosed]
                } else if gpu.unknown {
                    vec![Wait::GpuUnknown]
                } else {
                    shares.why_not_on_gpu(w, needs(w), wants)
                };
                if !waits.is_empty() {
                    short.insert(name.as_str(), waits);
                }
            }
            short
        })
        .collect();

    let patient = |w: &Waiting, kept: Option<u64>| {
        // A start that came to nothing is over in seconds.
        (w.hold.is_none() || w.hold == Some(Hold::Backoff) && kept.is_some())
            && (w.facts.waited_ms >= rules.big_job_wait_ms
                || w.facts.passed_over >= rules.big_job_passes)
            // It cannot start anyway, so keep nothing from the others.
            && !(closed && w.share(GPU).is_some())
            // What finished jobs have left behind, and jobs that do not stop,
            // may stay for ever. Then the others need not wait as well.
            && shares.may_come_free(w, needs(w))
    };
    // If it would not even fit without our jobs, stopping them brings nothing,
    // so they may go on.
    let is_ours = |w: &Waiting, kept: Option<u64>| {
        let outside = needs(w) > all + stuck;
        needs(w) <= all || outside && kept.is_some() && w.outside_ms < OUTSIDE_PATIENCE_MS
    };
    let may_keep = |i: usize, kept: Option<u64>| patient(line[i], kept) && is_ours(line[i], kept);

    let names: BTreeSet<&str> = line
        .iter()
        .flat_map(|w| w.facts.shares.keys().map(String::as_str))
        .collect();
    let shares_kept: BTreeMap<&str, Kept> = names
        .into_iter()
        .filter_map(|name| {
            let at = (0..line.len())
                .find(|&i| line[i].share(name).is_some() && may_keep(i, line[i].shares_kept_ms))?;
            let w = line[at];
            let since_ms = w.shares_kept_ms.unwrap_or(now_ms);
            let kept = Kept {
                at,
                id: w.facts.id,
                limits: shares.limits(w, name, needs(w), since_ms),
            };
            Some((name, kept))
        })
        .collect();
    // Only those behind the one that waits have to make room for it.
    let share_kept_for = |i: usize, name: &str| -> Option<JobId> {
        let (kept, w) = (shares_kept.get(name)?, line[i]);
        let more = |amount| match amount {
            Amount::Jobs => Some(1),
            Amount::Share => w.share(name),
            Amount::Memory => w.facts.uses_gpu.then(|| needs(w)),
        };
        (i > kept.at && !kept.leaves_room_for(more)).then_some(kept.id)
    };
    let has_all_shares = |i: usize| {
        // Memory is not given away either while macOS has not answered yet.
        let is_unknown = |wait: &Wait| *wait == Wait::GpuUnknown && line[i].mem_kept_ms.is_some();
        let mut names = line[i].facts.shares.keys();
        short_of[i].values().flatten().all(is_unknown)
            && names.all(|name| share_kept_for(i, name).is_none())
    };
    // While it has to wait for shares, memory would only lie idle.
    let mem_kept = (0..line.len())
        .find(|&i| has_all_shares(i) && may_keep(i, line[i].mem_kept_ms))
        .map(|at| {
            let w = line[at];
            let since_ms = w.mem_kept_ms.unwrap_or(now_ms);
            let limit = limit(all, needs(w), since_ms, going(), |a| Some(a.takes_mb()));
            Kept {
                at,
                id: w.facts.id,
                limits: vec![(Amount::Memory, limit)],
            }
        });
    let mem_kept_for = |i: usize| -> Option<JobId> {
        let kept = mem_kept.as_ref()?;
        let more = |_| Some(needs(line[i]));
        (i > kept.at && !kept.leaves_room_for(more)).then_some(kept.id)
    };

    let mut plan = Plan {
        mem_for: mem_kept.as_ref().map(|kept| kept.id),
        shares_for: shares_kept.values().map(|kept| kept.id).collect(),
        ..Plan::default()
    };
    for kept in shares_kept.values().chain(&mem_kept) {
        let after = kept.limits.iter().flat_map(|(_, limit)| limit.waits_for());
        plan.after.entry(kept.id).or_default().extend(after);
    }

    // What each of them lacks. `None` stands for memory.
    let lacks: Vec<BTreeMap<Option<&str>, Vec<Wait>>> = (0..line.len())
        .map(|i| {
            let w = line[i];
            let mut lacks = BTreeMap::new();
            if short_of_memory[i] {
                let wait = Wait::Memory {
                    short_mb: unsigned(needs(w) - room),
                    outside: needs(w) > all + stuck,
                };
                lacks.insert(None, vec![wait]);
            } else if let Some(for_job) = mem_kept_for(i) {
                lacks.insert(None, vec![Wait::KeptFree { for_job }]);
            }
            for name in w.facts.shares.keys() {
                if let Some(waits) = short_of[i].get(name.as_str()) {
                    lacks.insert(Some(name.as_str()), waits.clone());
                } else if let Some(for_job) = share_kept_for(i, name) {
                    lacks.insert(Some(name.as_str()), vec![Wait::KeptFree { for_job }]);
                }
            }
            lacks
        })
        .collect();

    for (w, lacks_now) in line.iter().zip(&lacks) {
        let mut waits: Vec<Wait> = Vec::new();
        if let Some(hold) = w.hold {
            waits.push(Wait::Hold(hold));
        } else {
            for wait in lacks_now.values().flatten() {
                if !waits.contains(wait) {
                    waits.push(wait.clone());
                }
            }
        }
        if waits.is_empty() && plan.start.is_none() {
            plan.start = Some(w.facts.id);
            plan.passes = passed_by(w, &line, &lacks);
        }
        plan.line.push((w.facts.id, waits));
    }
    plan
}

impl Kept {
    /// `more`: how much somebody else takes of each amount, if any.
    fn leaves_room_for(&self, more: impl Fn(Amount) -> Option<i64>) -> bool {
        self.limits
            .iter()
            .all(|(amount, limit)| more(*amount).is_none_or(|more| limit.leaves_room_for(more)))
    }
}

/// What the jobs take that are there, apart from memory.
struct Taken<'a> {
    active: &'a [Active],
    gpu: &'a Gpu,
    rules: &'a Rules,
}

impl Taken<'_> {
    fn total(&self, name: &str) -> u32 {
        self.rules.shares.get(name).copied().unwrap_or(0)
    }

    /// If macOS does not say how much memory there is, one at a time is safe.
    fn slots(&self) -> u32 {
        match self.gpu.limit_mb {
            None if !self.gpu.unknown => self.gpu.slots.min(1),
            _ => self.gpu.slots,
        }
    }

    /// Those that are over.
    fn left_behind(&self, name: &str) -> impl Iterator<Item = (JobId, i64)> {
        let over = self.gpu.left_behind.iter().filter(move |_| name == GPU);
        over.map(|&(id, share)| (id, i64::from(share)))
    }

    /// How many nobody waits for, and what they take: they are over, or were
    /// asked to stop long ago.
    fn stays(&self, name: &str) -> (i64, i64) {
        let stuck = self.active.iter().filter(|a| a.stuck);
        let stuck = stuck.filter_map(|a| a.share(name));
        let left = self.left_behind(name).map(|(_, share)| share);
        let (mut jobs, mut sum) = (0, 0);
        for share in stuck.chain(left) {
            jobs += 1;
            sum += share;
        }
        (jobs, sum)
    }

    /// Everybody who takes something of it, and how much.
    fn by(&self, name: &str) -> BTreeMap<JobId, i64> {
        let there = self.active.iter();
        let there = there.filter_map(|a| Some((a.id, a.share(name)?)));
        there.chain(self.left_behind(name)).collect()
    }

    fn why_not(&self, name: &str, wants: u32) -> Option<Wait> {
        let (by, total) = (self.by(name), self.total(name));
        let taken: i64 = by.values().sum();
        (taken + i64::from(wants) > i64::from(total)).then(|| Wait::Share {
            name: name.to_owned(),
            wants,
            taken: unsigned(taken),
            by: by.into_keys().collect(),
            total,
        })
    }

    fn why_not_on_gpu(&self, w: &Waiting, need: i64, wants: u32) -> Vec<Wait> {
        let mut waits = Vec::new();
        let (by, slots) = (self.by(GPU), self.slots());
        if by.len() as i64 >= i64::from(slots) {
            let by = by.into_keys().collect();
            waits.push(Wait::GpuSlots { slots, by });
        }
        if w.facts.uses_gpu
            && let Some(most) = self.gpu.limit_mb
        {
            let on_gpu = || self.active.iter().filter(|a| a.uses_gpu);
            let alone = on_gpu().next().is_none() && self.gpu.left_behind_mb < HELPER_MB;
            let taken: i64 = on_gpu().map(Active::takes_mb).sum();
            let short = taken + signed(self.gpu.left_behind_mb) + need - signed(most);
            if !alone && short > 0 {
                let short_mb = unsigned(short);
                waits.push(Wait::GpuMemory { short_mb });
            }
        }
        waits.extend(self.why_not(GPU, wants));
        waits
    }

    /// Whether it gets its shares once those have ended that will end.
    fn may_come_free(&self, w: &Waiting, need: i64) -> bool {
        let share_fits = |(name, &wants): (&String, &u32)| {
            i64::from(wants) + self.stays(name).1 <= i64::from(self.total(name))
        };
        let slot_fits = w.share(GPU).is_none() || self.stays(GPU).0 < i64::from(self.slots());
        let left_mb = self.gpu.left_behind_mb;
        let memory_fits = match self.gpu.limit_mb {
            Some(most) if w.facts.uses_gpu && left_mb >= HELPER_MB => {
                need + signed(left_mb) <= signed(most)
            }
            _ => true,
        };
        w.facts.shares.iter().all(share_fits) && slot_fits && memory_fits
    }

    /// All that has to be kept free of this kind for `w`.
    fn limits(&self, w: &Waiting, name: &str, need: i64, since_ms: u64) -> Vec<(Amount, Limit)> {
        let going = || self.active.iter().filter(|a| !a.stuck);
        let (jobs, share) = self.stays(name);
        let all = i64::from(self.total(name)) - share;
        let wants = w.share(name).unwrap_or(0);
        let mut limits = vec![(
            Amount::Share,
            limit(all, wants, since_ms, going(), |a| a.share(name)),
        )];
        if name != GPU {
            return limits;
        }
        let slots = i64::from(self.slots()) - jobs;
        let one = |a: &Active| a.share(GPU).map(|_| 1);
        limits.push((Amount::Jobs, limit(slots, 1, since_ms, going(), one)));
        if w.facts.uses_gpu
            && let Some(most) = self.gpu.limit_mb
        {
            let left = signed(most) - signed(self.gpu.left_behind_mb);
            let takes = |a: &Active| a.uses_gpu.then(|| a.takes_mb());
            limits.push((Amount::Memory, limit(left, need, since_ms, going(), takes)));
        }
        limits
    }
}

/// Those that came before `first`, and still wait for something that it uses.
fn passed_by(
    first: &Waiting,
    line: &[&Waiting],
    lacks: &[BTreeMap<Option<&str>, Vec<Wait>>],
) -> Vec<JobId> {
    let entered = |w: &Waiting| (w.facts.line_no, w.facts.id);
    let mut passed = BTreeSet::new();
    for (w, lacks) in line.iter().zip(lacks) {
        let minds = lacks
            .keys()
            .any(|kind| kind.is_none_or(|name| first.share(name).is_some()));
        if entered(w) < entered(first) && w.hold.is_none() && minds {
            passed.insert(w.facts.id);
        }
    }
    passed.into_iter().collect()
}

#[cfg(test)]
#[path = "admission_tests.rs"]
mod tests;
