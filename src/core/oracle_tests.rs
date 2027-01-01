//! A second opinion. Every rule is written down here once more, in the most
//! naive way that comes to mind: from what the rules promise, not from how the
//! other files keep the promise. Then both are asked about thousands of made-up
//! situations, and a made-up machine runs for hours with the real ones.
//!
//! The dice have fixed seeds, so whatever fails here fails again.

use std::cell::Cell;
use std::collections::BTreeSet;

use super::admission::{Active, Gpu, Hold, Plan, Wait, Waiting, plan};
use super::gpu::{Allowed, Book};
use super::model::{JobId, Level};
use super::order::{Facts, RULES, Rule, key, seats};
use super::pressure::{Danger, Gauge, Reading};
use super::rules::Rules;
use super::shares::Shares;
use super::victim::{Act, Candidate, Stopper, Stopping, pick};

const SECOND: u64 = 1_000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;
const DAY_SECS: i64 = 86_400;

/// A small random generator (splitmix64), so that no crate is needed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        mix(self.0)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.roll() % n
    }

    /// Both ends are possible.
    fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.below(high - low + 1)
    }

    fn one_in(&mut self, n: u64) -> bool {
        self.below(n) == 0
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.below(all.len() as u64) as usize]
    }

    fn shuffle<T>(&mut self, all: &mut [T]) {
        for i in (1..all.len()).rev() {
            all.swap(i, self.below(i as u64 + 1) as usize);
        }
    }
}

fn mix(n: u64) -> u64 {
    let mut z = n;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn signed(mb: u64) -> i64 {
    i64::try_from(mb).expect("made-up amounts are small")
}

/// 47 GB in all, of which jobs can have 40.
fn rules() -> Rules {
    Rules {
        reserve_mb: 7_000,
        danger_line_mb: 7_000,
        shares: shares(&[("gpu", 100), ("license", 3), ("site", 40)]),
        ..Rules::for_machine(47_000, 1_000_000)
    }
}

fn shares(of: &[(&str, u32)]) -> Shares {
    of.iter().map(|&(name, n)| (name.to_owned(), n)).collect()
}

/// Whoever uses the GPU always has a share of it. Others may have one as well.
fn some_shares(dice: &mut Dice, uses_gpu: bool) -> Shares {
    let mut some = Shares::new();
    if uses_gpu || dice.one_in(5) {
        some.insert("gpu".into(), dice.of(&[1, 10, 25, 40, 50, 50, 60, 100]));
    }
    if dice.one_in(4) {
        some.insert("license".into(), dice.between(1, 3) as u32);
    }
    if dice.one_in(4) {
        some.insert("site".into(), dice.between(1, 4) as u32 * 10);
    }
    some
}

// ---------------------------------------------------------------- the order

thread_local! {
    /// What the senseless orders below make of a job depends on this.
    static WHIM: Cell<u64> = const { Cell::new(0) };
}

fn by_whim(job: &Facts) -> i64 {
    (mix(job.id as u64 ^ WHIM.get()) % 5) as i64
}

fn by_changing_whim(job: &Facts) -> i64 {
    mix(job.id as u64 ^ job.waited_ms ^ WHIM.get()) as i64
}

fn smallest_first(job: &Facts) -> i64 {
    signed(job.need_mb)
}

fn largest_first(job: &Facts) -> i64 {
    -signed(job.need_mb)
}

fn latest_first(job: &Facts) -> i64 {
    -job.line_no
}

const WHIMS: [(&str, Rule); 5] = [
    ("whim", by_whim),
    ("changing whim", by_changing_whim),
    ("smallest first", smallest_first),
    ("largest first", largest_first),
    ("latest first", latest_first),
];

/// All ways to write `order` in the configuration.
fn written_orders() -> [Vec<(&'static str, Rule)>; 5] {
    let [level, turns] = RULES;
    [
        vec![level, turns],
        vec![turns, level],
        vec![level],
        vec![turns],
        vec![],
    ]
}

fn some_order(dice: &mut Dice) -> Vec<(&'static str, Rule)> {
    if dice.one_in(3) {
        WHIM.set(dice.roll());
        vec![dice.of(&WHIMS), dice.of(&WHIMS)]
    } else {
        written_orders()[dice.below(5) as usize].clone()
    }
}

fn rank(level: Level) -> i64 {
    match level {
        Level::Urgent => 0,
        Level::High => 1,
        Level::Normal => 2,
        Level::Low => 3,
    }
}

/// The first difference decides. Those without a place are behind all that
/// have one, and whoever came first has the last word.
fn comes_before(a: &Facts, b: &Facts, order: &[(&'static str, Rule)]) -> bool {
    for (name, rule) in order {
        let look = |f: &Facts| match *name {
            "level" => rank(f.level),
            "turns" => f.place.unwrap_or(i64::MAX),
            _ => rule(f),
        };
        if look(a) != look(b) {
            return look(a) < look(b);
        }
    }
    a.line_no < b.line_no
}

fn some_facts(dice: &mut Dice, count: u64) -> Vec<Facts> {
    let mut numbers: Vec<i64> = (1..=count as i64).collect();
    dice.shuffle(&mut numbers);
    let mut places = numbers.clone();
    dice.shuffle(&mut places);
    let needs: Vec<u64> = (0..count).map(|_| dice.between(1, 90) * 500).collect();
    let gpu: Vec<bool> = (0..count).map(|_| dice.one_in(2)).collect();
    (0..count as usize)
        .map(|i| Facts {
            id: i as JobId + 1,
            level: dice.of(Level::ALL),
            folder: "/work".into(),
            submitter: dice.of(&["ann", "ben", "cleo"]).into(),
            need_mb: needs[i],
            least_mb: needs[i] / dice.of(&[1, 1, 2]),
            uses_gpu: gpu[i],
            shares: some_shares(dice, gpu[i]),
            can_stop: dice.one_in(2),
            waited_ms: dice.of(&[0, 15 * MINUTE - 1, 15 * MINUTE, HOUR]),
            line_no: numbers[i],
            place: dice.one_in(2).then_some(places[i]),
            passed_over: dice.of(&[0, 0, 4, 5, 9]) as u32,
            memory_stops: dice.below(3) as u32,
            held: false,
        })
        .collect()
}

#[test]
fn sorting_by_the_numbers_gives_the_order_that_was_promised() {
    let mut dice = Dice(1);
    for _ in 0..10_000 {
        let order = some_order(&mut dice);
        let count = dice.between(2, 9);
        let jobs = some_facts(&mut dice, count);
        let mut sorted: Vec<&Facts> = jobs.iter().collect();
        sorted.sort_by_key(|job| key(job, &order));
        for pair in sorted.windows(2) {
            assert!(comes_before(pair[0], pair[1], &order), "{pair:?}");
        }
    }
}

/// Go through the queue from its beginning. Whoever has nobody in line on that
/// level gets the next place.
fn seats_by_hand(jobs: &[Facts], last_place: i64) -> Vec<(JobId, i64)> {
    let mut jobs = jobs.to_vec();
    let mut given = Vec::new();
    loop {
        let next = jobs
            .iter()
            .filter(|job| {
                !jobs.iter().any(|other| {
                    other.place.is_some()
                        && other.submitter == job.submitter
                        && other.level == job.level
                })
            })
            .min_by_key(|job| job.line_no)
            .map(|job| job.id);
        let Some(id) = next else { return given };
        let place = last_place + given.len() as i64 + 1;
        given.push((id, place));
        for job in jobs.iter_mut().filter(|job| job.id == id) {
            job.place = Some(place);
        }
    }
}

#[test]
fn everyone_has_one_job_in_line_per_level() {
    let mut dice = Dice(2);
    for _ in 0..10_000 {
        let count = dice.below(12);
        let jobs = some_facts(&mut dice, count);
        let last = count as i64 + dice.below(3) as i64;
        let mut got = seats(&jobs, last);
        got.sort_by_key(|&(_, place)| place);
        assert_eq!(got, seats_by_hand(&jobs, last), "{jobs:?}");
    }
}

// ----------------------------------------------------------- who may start

/// All that `plan` is told, and the rules worked out one sentence at a time.
#[derive(Debug)]
struct Situation {
    now_ms: u64,
    available_mb: u64,
    waiting: Vec<Waiting>,
    active: Vec<Active>,
    gpu: Gpu,
    rules: Rules,
}

/// What a job takes now or may still take: what is promised to it, or more if
/// it uses more.
fn takes(a: &Active) -> i64 {
    signed(a.held_mb.max(a.used_mb))
}

impl Situation {
    fn plan(&self) -> Plan {
        plan(
            self.now_ms,
            self.available_mb,
            &self.waiting,
            &self.active,
            &self.gpu,
            &self.rules,
        )
    }

    /// Available, less the reserve, less what running jobs may still take.
    fn room(&self) -> i64 {
        let promised: i64 = self
            .active
            .iter()
            .map(|a| signed(a.held_mb.saturating_sub(a.used_mb)))
            .sum();
        signed(self.available_mb) - signed(self.rules.reserve_mb) - promised
    }

    /// What there would be if all our jobs were gone. What cannot be stopped
    /// does not come back, and may still take the rest of what it was promised.
    fn all(&self) -> i64 {
        let ours: i64 = self.active.iter().filter(|a| !a.stuck).map(takes).sum();
        self.room() + ours
    }

    fn short_of_memory(&self, w: &Waiting) -> bool {
        self.need(w) > self.room()
    }

    /// Not even if all our jobs were gone, also those that do not stop.
    fn outside_programs_have_it(&self, w: &Waiting) -> bool {
        let stuck: i64 = self.active.iter().filter(|a| a.stuck).map(takes).sum();
        self.need(w) > self.all() + stuck
    }

    fn using_gpu(&self) -> impl Iterator<Item = &Active> {
        self.active.iter().filter(|a| a.uses_gpu)
    }

    /// Either somebody has to say "go on", or a GPU job does not stop.
    fn gpu_is_closed(&self) -> bool {
        self.gpu.closed || self.using_gpu().any(|a| a.stuck)
    }

    /// One at a time if nobody knows how much memory there is.
    fn slots(&self) -> i64 {
        match self.gpu.limit_mb {
            None if !self.gpu.unknown => i64::from(self.gpu.slots.min(1)),
            _ => i64::from(self.gpu.slots),
        }
    }

    fn total(&self, name: &str) -> i64 {
        i64::from(self.rules.shares[name])
    }

    /// Everybody who has a share of it, and how much. A finished job of which
    /// something is left keeps that of the GPU, and no other.
    fn holders(&self, name: &str) -> Vec<(JobId, i64)> {
        let mut holders = Vec::new();
        for a in &self.active {
            if let Some(&share) = a.shares.get(name) {
                holders.push((a.id, i64::from(share)));
            }
        }
        if name == "gpu" {
            for &(id, share) in &self.gpu.left_behind {
                holders.push((id, i64::from(share)));
            }
        }
        holders.sort_unstable();
        holders
    }

    fn taken(&self, name: &str) -> i64 {
        self.holders(name).iter().map(|(_, share)| share).sum()
    }

    /// Those of them that may stay for ever.
    fn stays(&self, name: &str) -> Vec<(JobId, i64)> {
        let mut holders = self.holders(name);
        holders.retain(|(id, _)| !self.active.iter().any(|a| a.id == *id && !a.stuck));
        holders
    }

    fn no_slot(&self) -> bool {
        self.holders("gpu").len() as i64 >= self.slots()
    }

    /// Nobody looks at this limit while no other job computes on the GPU. A big
    /// rest of a finished one counts like a job.
    fn over_gpu_memory_by(&self, w: &Waiting) -> i64 {
        let Some(limit) = self.gpu.limit_mb else {
            return 0;
        };
        let nobody_there = self.using_gpu().count() == 0 && self.gpu.left_behind_mb < 1_024;
        if nobody_there || !w.facts.uses_gpu {
            return 0;
        }
        let taken: i64 = self.using_gpu().map(takes).sum();
        let sum = taken + signed(self.gpu.left_behind_mb) + self.need(w);
        (sum - signed(limit)).max(0)
    }

    /// The margin on top of what it has used is only asked for if all of it is
    /// there once all of ours are gone.
    fn need(&self, w: &Waiting) -> i64 {
        let stuck: i64 = self.active.iter().filter(|a| a.stuck).map(takes).sum();
        let with_margin = signed(w.facts.need_mb);
        if self.all() + stuck < with_margin {
            with_margin.min(signed(w.facts.least_mb))
        } else {
            with_margin
        }
    }

    fn wants(&self, w: &Waiting, name: &str) -> i64 {
        i64::from(w.facts.shares[name])
    }

    /// There is not enough of it now, whoever else may want it.
    fn short_of(&self, w: &Waiting, name: &str) -> bool {
        let share_is_short = self.taken(name) + self.wants(w, name) > self.total(name);
        share_is_short
            || name == "gpu"
                && (self.gpu_is_closed()
                    || self.gpu.unknown
                    || self.no_slot()
                    || self.over_gpu_memory_by(w) > 0)
    }

    fn has_waited_long(&self, w: &Waiting) -> bool {
        w.facts.waited_ms >= self.rules.big_job_wait_ms
            || w.facts.passed_over >= self.rules.big_job_passes
    }

    /// If all our jobs ended that will end, would it get all its shares?
    fn could_get_its_shares(&self, w: &Waiting) -> bool {
        for name in w.facts.shares.keys() {
            let stays = self.stays(name);
            let sum: i64 = stays.iter().map(|(_, share)| share).sum();
            if sum + self.wants(w, name) > self.total(name) {
                return false;
            }
            if name == "gpu" && (self.gpu_is_closed() || stays.len() as i64 >= self.slots()) {
                return false;
            }
        }
        // Below 1 GB a rest does not matter to a job that is alone.
        let rest = self.gpu.left_behind_mb;
        let limit = self.gpu.limit_mb.map_or(i64::MAX, signed);
        !w.facts.uses_gpu || rest < 1_024 || self.need(w) + signed(rest) <= limit
    }

    /// May something be kept free for it, and would that help? Whoever has just
    /// failed to start keeps what it had. If something was kept free already,
    /// other programs may be in the way for a while.
    fn deserves(&self, w: &Waiting, kept_ms: Option<u64>) -> bool {
        let could_start = match w.hold {
            None => true,
            Some(Hold::Backoff) => kept_ms.is_some(),
            Some(_) => false,
        };
        let fits_without_ours = self.need(w) <= self.all();
        let only_for_a_while =
            self.outside_programs_have_it(w) && kept_ms.is_some() && w.outside_ms < 5 * MINUTE;
        could_start
            && self.has_waited_long(w)
            && self.could_get_its_shares(w)
            && (fits_without_ours || only_for_a_while)
    }

    fn first(&self, who: impl Fn(&Waiting) -> bool) -> Option<&Waiting> {
        self.waiting.iter().find(|w| {
            who(w)
                && !self.waiting.iter().any(|other| {
                    who(other) && comes_before(&other.facts, &w.facts, &self.rules.order)
                })
        })
    }

    /// Every kind of share is kept for the first that wants it and deserves it,
    /// whether it is short of this one or of something else.
    fn share_is_for(&self, name: &str) -> Option<&Waiting> {
        self.first(|w| w.facts.shares.contains_key(name) && self.deserves(w, w.shares_kept_ms))
    }

    fn cannot_have(&self, w: &Waiting, name: &str) -> bool {
        self.short_of(w, name) || self.share_kept_from(w, name).is_some()
    }

    /// Memory is for the first that deserves it and has all of its shares. If it
    /// was so before, it does not matter that nobody can say yet how much memory
    /// the GPU has.
    fn memory_is_for(&self) -> Option<&Waiting> {
        self.first(|w| {
            let not_yet = self.gpu.unknown && !self.gpu_is_closed() && w.mem_kept_ms.is_some();
            let has = |name: &String| {
                let is_there = name == "gpu" && not_yet || !self.short_of(w, name);
                is_there && self.share_kept_from(w, name).is_none()
            };
            w.facts.shares.keys().all(has) && self.deserves(w, w.mem_kept_ms)
        })
    }

    fn going(&self) -> impl Iterator<Item = &Active> {
        self.active.iter().filter(|a| !a.stuck)
    }

    /// Would this one make the first one wait longer, for lack of memory?
    fn takes_memory_of(&self, first: &Waiting, w: &Waiting) -> bool {
        let since = first.mem_kept_ms.unwrap_or(self.now_ms);
        let (all, need) = (self.all(), self.need(first));
        let (old, new) = old_and_new(self.going(), since, all - need, takes);
        !still_fits(all, need, old, new, self.need(w))
    }

    /// The same for a kind of share. That of the GPU goes together with the
    /// number of jobs on it, and with their memory if both compute there.
    fn takes_share_of(&self, first: &Waiting, w: &Waiting, name: &str) -> bool {
        let since = first.shares_kept_ms.unwrap_or(self.now_ms);
        let share = |a: &Active| a.shares.get(name).map_or(0, |&share| i64::from(share));
        let stays = self.stays(name);
        let all = self.total(name) - stays.iter().map(|(_, share)| share).sum::<i64>();
        let wants = self.wants(first, name);
        let (old, new) = old_and_new(self.going(), since, all - wants, share);
        if !still_fits(all, wants, old, new, self.wants(w, name)) {
            return true;
        }
        if name != "gpu" {
            return false;
        }
        let one = |a: &Active| i64::from(a.shares.contains_key("gpu"));
        let slots = self.slots() - stays.len() as i64;
        let (old, new) = old_and_new(self.going(), since, slots - 1, one);
        if !still_fits(slots, 1, old, new, 1) {
            return true;
        }
        let Some(limit) = self.gpu.limit_mb else {
            return false;
        };
        if !first.facts.uses_gpu || !w.facts.uses_gpu {
            return false;
        }
        let all = signed(limit) - signed(self.gpu.left_behind_mb);
        let need = self.need(first);
        let (old, new) = old_and_new(self.using_gpu(), since, all - need, takes);
        !still_fits(all, need, old, new, self.need(w))
    }

    fn is_behind(&self, w: &Waiting, first: &Waiting) -> bool {
        comes_before(&first.facts, &w.facts, &self.rules.order)
    }

    fn memory_kept_from(&self, w: &Waiting) -> Option<JobId> {
        let first = self.memory_is_for()?;
        let delays = self.is_behind(w, first) && self.takes_memory_of(first, w);
        delays.then_some(first.facts.id)
    }

    fn share_kept_from(&self, w: &Waiting, name: &str) -> Option<JobId> {
        let first = self.share_is_for(name)?;
        let delays = self.is_behind(w, first) && self.takes_share_of(first, w, name);
        delays.then_some(first.facts.id)
    }

    fn cannot_have_memory(&self, w: &Waiting) -> bool {
        self.short_of_memory(w) || self.memory_kept_from(w).is_some()
    }

    fn may_start(&self, w: &Waiting) -> bool {
        let mut names = w.facts.shares.keys();
        w.hold.is_none()
            && !self.cannot_have_memory(w)
            && names.all(|name| !self.cannot_have(w, name))
    }

    /// Who came earlier and lacks something that this one uses. Everybody uses
    /// memory.
    fn passed_by(&self, started: &Waiting) -> Vec<JobId> {
        let mut passed = Vec::new();
        for w in &self.waiting {
            let mut names = w.facts.shares.keys();
            let minds = self.cannot_have_memory(w)
                || names.any(|n| started.facts.shares.contains_key(n) && self.cannot_have(w, n));
            if w.facts.line_no < started.facts.line_no && w.hold.is_none() && minds {
                passed.push(w.facts.id);
            }
        }
        passed.sort_unstable();
        passed
    }

    /// All that has to be said about it, in any order.
    fn reasons(&self, w: &Waiting) -> Vec<Wait> {
        if let Some(hold) = w.hold {
            return vec![Wait::Hold(hold)];
        }
        let mut all = Vec::new();
        let mut kept_for = Vec::new();
        if self.short_of_memory(w) {
            all.push(Wait::Memory {
                short_mb: (self.need(w) - self.room()) as u64,
                outside: self.outside_programs_have_it(w),
            });
        } else {
            kept_for.extend(self.memory_kept_from(w));
        }
        for (name, &wants) in &w.facts.shares {
            if !self.short_of(w, name) {
                kept_for.extend(self.share_kept_from(w, name));
                continue;
            }
            if name == "gpu" && self.gpu_is_closed() {
                all.push(Wait::GpuClosed);
                continue;
            }
            if name == "gpu" && self.gpu.unknown {
                all.push(Wait::GpuUnknown);
                continue;
            }
            let by: Vec<JobId> = self.holders(name).iter().map(|(id, _)| *id).collect();
            if name == "gpu" && self.no_slot() {
                all.push(Wait::GpuSlots {
                    slots: self.slots() as u32,
                    by: by.clone(),
                });
            }
            if name == "gpu" && self.over_gpu_memory_by(w) > 0 {
                all.push(Wait::GpuMemory {
                    short_mb: self.over_gpu_memory_by(w) as u64,
                });
            }
            let taken = self.taken(name);
            if taken + i64::from(wants) > self.total(name) {
                all.push(Wait::Share {
                    name: name.clone(),
                    wants,
                    taken: taken as u64,
                    by,
                    total: self.total(name) as u32,
                });
            }
        }
        kept_for.sort_unstable();
        kept_for.dedup();
        all.extend(
            kept_for
                .into_iter()
                .map(|for_job| Wait::KeptFree { for_job }),
        );
        all
    }
}

/// Old ones ran already when we began to keep something free. A new one that
/// takes more than is there beside the first one counts for nothing: the first
/// one has to wait for it whatever else happens, and then it is gone.
fn old_and_new<'a>(
    active: impl Iterator<Item = &'a Active>,
    since_ms: u64,
    beside: i64,
    takes: impl Fn(&Active) -> i64,
) -> (i64, i64) {
    active.fold((0, 0), |(old, new), a| {
        if a.started_ms < since_ms {
            (old + takes(a), new)
        } else if takes(a) > beside {
            (old, new)
        } else {
            (old, new + takes(a))
        }
    })
}

/// If the first one fits together with the old ones, it does not have to wait
/// for them, so they count. If not, it has to wait for them in any case.
fn still_fits(all: i64, first: i64, old: i64, new: i64, more: i64) -> bool {
    if first + old <= all {
        first + old + new + more <= all
    } else {
        first + new + more <= all
    }
}

fn some_active(dice: &mut Dice, id: JobId, now_ms: u64) -> Active {
    let held_mb = dice.between(1, 40) * 500;
    let used_mb = match dice.below(4) {
        0 => 0,
        1 => held_mb / 2,
        2 => held_mb,
        _ => held_mb + dice.between(0, 4) * 500,
    };
    let uses_gpu = dice.one_in(2);
    Active {
        id,
        uses_gpu,
        shares: some_shares(dice, uses_gpu),
        held_mb,
        used_mb,
        started_ms: now_ms - dice.between(0, 6) * 10 * MINUTE,
        stuck: dice.one_in(15),
    }
}

fn some_situation(dice: &mut Dice) -> Situation {
    let now_ms = 10 * HOUR;
    let count = dice.between(1, 7);
    let waiting = some_facts(dice, count)
        .into_iter()
        .map(|facts| Waiting {
            hold: dice.one_in(8).then_some(match dice.below(4) {
                0 => Hold::LeftBehind,
                1 => Hold::Backoff,
                2 => Hold::Tried,
                _ => Hold::Calm { left_ms: 7 },
            }),
            mem_kept_ms: dice
                .one_in(2)
                .then_some(now_ms - dice.between(0, 6) * 10 * MINUTE),
            shares_kept_ms: dice
                .one_in(2)
                .then_some(now_ms - dice.between(0, 6) * 10 * MINUTE),
            outside_ms: dice.of(&[0, 5 * MINUTE - 1, 5 * MINUTE]),
            facts,
        })
        .collect();
    let running = dice.below(5);
    let active: Vec<Active> = (0..running)
        .map(|i| some_active(dice, 100 + i as JobId, now_ms))
        .collect();
    // All amounts are multiples of 500, so that many fit exactly. One more or
    // less shows whether the limit itself is on the right side.
    let mut available_mb = 7_000 + dice.between(0, 80) * 500;
    match dice.below(6) {
        0 => available_mb += 1,
        1 => available_mb -= 1,
        2 => available_mb = dice.below(8_000),
        _ => {}
    }
    Situation {
        now_ms,
        available_mb,
        waiting,
        gpu: Gpu {
            slots: dice.between(1, 4) as u32,
            limit_mb: (!dice.one_in(10)).then(|| dice.between(20, 90) * 500),
            closed: dice.one_in(12),
            unknown: dice.one_in(12),
            left_behind_mb: dice.of(&[0, 0, 0, 0, 1_024, 5_000]),
            left_behind: (0..dice.of(&[0, 0, 0, 0, 1, 2]))
                .map(|n| (50 + n, dice.of(&[1, 20, 50])))
                .collect(),
        },
        active,
        rules: Rules {
            order: some_order(dice),
            shares: shares(&[
                ("gpu", dice.of(&[100, 100, 200, 60])),
                ("license", dice.of(&[3, 3, 5])),
                ("site", 40),
            ]),
            ..rules()
        },
    }
}

#[test]
fn the_plan_is_what_working_it_out_by_hand_gives() {
    let mut dice = Dice(3);
    let (mut starts, mut passes, mut kept, mut both, mut several) = (0, 0, 0, 0, 0);
    for round in 0..30_000 {
        let s = some_situation(&mut dice);
        let plan = s.plan();
        let id = |w: Option<&Waiting>| w.map(|w| w.facts.id);
        assert_eq!(plan.mem_for, id(s.memory_is_for()), "{round}: {s:#?}");
        let names = s.rules.shares.keys();
        let shares_for: BTreeSet<JobId> = names.filter_map(|n| id(s.share_is_for(n))).collect();
        assert_eq!(plan.shares_for, shares_for, "{round}: {s:#?}");
        let first = s.first(|w| s.may_start(w));
        assert_eq!(plan.start, id(first), "{round}: {s:#?}");
        let mut passed = plan.passes.clone();
        passed.sort_unstable();
        let by_hand = first.map(|w| s.passed_by(w)).unwrap_or_default();
        assert_eq!(passed, by_hand, "{round}: {s:#?}");

        starts += usize::from(plan.start.is_some());
        passes += plan.passes.len();
        let is_kept = |w: &Wait| matches!(w, Wait::KeptFree { .. });
        kept += usize::from(plan.line.iter().any(|(_, w)| w.iter().any(is_kept)));
        both += usize::from(plan.mem_for.is_some() && !shares_for.is_empty());
        several += usize::from(shares_for.len() > 1);
    }
    // If the dice never led to these, the comparison would mean nothing.
    assert!(starts > 5_000, "{starts} starts");
    assert!(passes > 5_000, "{passes} passed over");
    assert!(kept > 1_000, "{kept} times something was kept free");
    assert!(both > 500, "{both} times both were");
    assert!(
        several > 500,
        "{several} times shares were kept for several"
    );
}

#[test]
fn the_line_names_everyone_once_in_order_and_with_a_true_reason() {
    let mut dice = Dice(4);
    for round in 0..15_000 {
        let s = some_situation(&mut dice);
        let line = s.plan().line;
        assert_eq!(line.len(), s.waiting.len(), "{round}: {s:#?}");
        let job = |id| s.waiting.iter().find(|w| w.facts.id == id).unwrap();
        for pair in line.windows(2) {
            let (a, b) = (job(pair[0].0), job(pair[1].0));
            assert!(comes_before(&a.facts, &b.facts, &s.rules.order), "{round}");
        }
        for (id, waits) in &line {
            let w = job(*id);
            assert_eq!(waits.is_empty(), s.may_start(w), "{round}: {id} {s:#?}");
            let sorted = |waits: &[Wait]| {
                let mut all: Vec<_> = waits.iter().map(|w| format!("{w:?}")).collect();
                all.sort_unstable();
                all
            };
            assert_eq!(sorted(waits), sorted(&s.reasons(w)), "{round}: {id} {s:#?}");
        }
    }
}

// ------------------------------------------------------------ whom to stop

/// Cross out everyone who has a reason to be spared, one reason at a time.
fn pick_by_hand(all: &[Candidate], rules: &Rules) -> Option<JobId> {
    let over = |c: &Candidate| {
        let more = signed(c.used_mb) - signed(c.asked_mb);
        let much = more * 100 >= signed(c.asked_mb) * signed(rules.over_request_percent);
        if much { more } else { 0 }
    };
    let mut left: Vec<&Candidate> = all.iter().collect();
    let lowest = left.iter().map(|c| rank(c.level)).max()?;
    left.retain(|c| rank(c.level) == lowest);
    let most = left.iter().map(|c| over(c)).max()?;
    left.retain(|c| over(c) == most);
    let fewest = left.iter().map(|c| c.memory_stops).min()?;
    left.retain(|c| c.memory_stops == fewest);
    let latest = left.iter().map(|c| c.started_ms).max()?;
    left.retain(|c| c.started_ms == latest);
    assert_eq!(left.len(), 1, "the dice give every job its own start");
    Some(left[0].id)
}

fn some_candidates(dice: &mut Dice, now_ms: u64) -> Vec<Candidate> {
    let count = dice.below(7);
    (0..count)
        .map(|i| {
            let asked_mb = dice.between(1, 8) * 1_000;
            Candidate {
                id: i as JobId + 1,
                level: dice.of(Level::ALL),
                asked_mb,
                used_mb: match dice.below(5) {
                    0 => asked_mb * 5 / 4 + 1,
                    1 => asked_mb * 5 / 4 - 1,
                    2 => asked_mb + 3_000,
                    _ => dice.below(asked_mb + 1),
                },
                memory_stops: dice.below(3) as u32,
                started_ms: now_ms - i * SECOND - dice.below(SECOND),
            }
        })
        .collect()
}

#[test]
fn the_one_to_stop_is_whoever_nothing_speaks_for() {
    let mut dice = Dice(5);
    let rules = rules();
    for _ in 0..30_000 {
        let mut all = some_candidates(&mut dice, HOUR);
        dice.shuffle(&mut all);
        assert_eq!(pick(&all, &rules), pick_by_hand(&all, &rules), "{all:?}");
    }
}

// ---------------------------------------------------- how short memory is

/// We begin to count again at some moment, and it may be decided earlier. What
/// had been read by then does not count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
struct Fresh {
    from_ms: u64,
    decided_ms: u64,
}

/// All readings since the last gap. Every question is answered by looking at
/// the whole tape again.
#[derive(Default, Debug)]
struct Tape(Vec<Reading>);

impl Tape {
    fn read(&mut self, reading: Option<Reading>) {
        match reading {
            None => self.0.clear(),
            Some(r) => {
                if self
                    .0
                    .last()
                    .is_some_and(|l| r.at_ms - l.at_ms > 30 * SECOND)
                {
                    self.0.clear();
                }
                self.0.push(r);
            }
        }
    }

    fn tail(&self) -> &[Reading] {
        &self.0[self.0.len().saturating_sub(25)..]
    }

    fn is_faster(&self, i: usize, pages_a_second: u64) -> bool {
        let Some(before) = i.checked_sub(1).map(|b| self.0[b]) else {
            return false;
        };
        let now = self.0[i];
        (now.pages_back - before.pages_back) * SECOND > pages_a_second * (now.at_ms - before.at_ms)
    }

    /// How much more swap than at any time in the last 20 seconds, but only
    /// since `from_ms`.
    fn swap_grew(&self, i: usize, from_ms: u64) -> u64 {
        let now = self.0[i];
        let least = self.0[..=i]
            .iter()
            .filter(|r| r.at_ms >= from_ms && r.at_ms + 20 * SECOND >= now.at_ms)
            .map(|r| r.swap_mb)
            .min();
        least.map_or(0, |least| now.swap_mb - least)
    }

    fn is_red(&self, i: usize, from_ms: u64, rules: &Rules) -> bool {
        let r = self.0[i];
        let warned = r.pressure >= 2;
        let fast = self.is_faster(i, rules.page_rate_red);
        let swaps = self.swap_grew(i, from_ms) >= 1_024;
        r.available_mb < rules.danger_line_mb && (warned || fast || swaps) || warned && fast
    }

    /// Five of the last six, all of them fresh.
    fn lasts(&self, fresh: Fresh, rules: &Rules) -> bool {
        let counts = |at_ms| at_ms >= fresh.from_ms && at_ms > fresh.decided_ms;
        (0..self.0.len())
            .rev()
            .take(6)
            .filter(|&i| counts(self.0[i].at_ms) && self.is_red(i, fresh.from_ms, rules))
            .count()
            >= 5
    }

    fn is_yellow(&self, i: usize, rules: &Rules) -> bool {
        let r = self.0[i];
        r.available_mb < rules.reserve_mb
            || r.pressure >= 2 && self.is_fast_for_three(i, rules)
            || self.swap_grew(i, 0) >= 256
    }

    fn is_fast_for_three(&self, i: usize, rules: &Rules) -> bool {
        i >= 2 && (i - 2..=i).all(|k| self.is_faster(k, rules.page_rate_yellow))
    }

    fn danger(&self, fresh: Fresh, rules: &Rules) -> Option<Danger> {
        let last = self.0.len().checked_sub(1)?;
        Some(if self.0[last].pressure >= 4 {
            Danger::Critical
        } else if self.lasts(fresh, rules) {
            Danger::Red
        } else if self.is_yellow(last, rules) {
            Danger::Yellow
        } else {
            Danger::None
        })
    }
}

/// A machine that is fine for a while, then has trouble for a while.
struct Weather {
    now: Reading,
    trouble: u64,
    left: u64,
}

impl Weather {
    fn new() -> Self {
        Weather {
            now: Reading {
                at_ms: HOUR,
                available_mb: 20_000,
                pressure: 1,
                pages_back: 0,
                swap_mb: 8_000,
            },
            trouble: 0,
            left: 0,
        }
    }

    fn next(&mut self, dice: &mut Dice) -> Option<Reading> {
        if self.left == 0 {
            self.trouble = dice.below(5);
            self.left = dice.between(1, 40);
        }
        self.left -= 1;
        let step = if dice.one_in(200) {
            dice.of(&[4_900, 12_000, 29_900, 30_000, 30_001, 40_000])
        } else {
            dice.between(990, 1_010)
        };
        self.now.at_ms += step;
        let bad = |dice: &mut Dice| dice.below(4) < self.trouble;
        self.now.available_mb = if bad(dice) {
            dice.of(&[6_999, 6_000, 3_000])
        } else {
            dice.of(&[7_000, 9_000, 20_000])
        };
        self.now.pressure = match (bad(dice), dice.below(12)) {
            (true, 0) if self.trouble >= 3 => 4,
            (true, _) => 2,
            _ => 1,
        };
        let rate = if bad(dice) {
            dice.of(&[9_000, 11_000, 49_000, 52_000])
        } else {
            0
        };
        self.now.pages_back += rate * step / SECOND;
        if bad(dice) {
            self.now.swap_mb += dice.of(&[0, 10, 100, 300, 1_000]);
        } else {
            self.now.swap_mb -= dice.below(200).min(self.now.swap_mb);
        }
        (!dice.one_in(300)).then_some(self.now)
    }
}

#[test]
fn danger_is_what_the_whole_tape_says() {
    let mut dice = Dice(6);
    let rules = rules();
    let mut seen = [0; 4];
    for _ in 0..100 {
        let (mut gauge, mut tape, mut weather) =
            (Gauge::default(), Tape::default(), Weather::new());
        let mut fresh = Fresh::default();
        for second in 0..400 {
            let reading = weather.next(&mut dice);
            gauge.read(reading, &rules);
            tape.read(reading);
            let danger = tape.danger(fresh, &rules);
            let why = gauge.why();
            assert_eq!(
                gauge.danger(),
                danger,
                "{second}: {why:?} {fresh:?} {:#?}",
                tape.tail()
            );
            if let Some(danger) = danger {
                seen[danger as usize] += 1;
            }
            if dice.one_in(60) {
                fresh.decided_ms = weather.now.at_ms;
                fresh.from_ms = weather.now.at_ms + dice.of(&[0, 10 * SECOND]);
                gauge.count_from(fresh.from_ms);
            }
        }
    }
    assert!(seen.iter().all(|&n| n > 1_000), "{seen:?}");
}

#[test]
fn quiet_is_the_time_since_anything_was_wrong() {
    let mut dice = Dice(7);
    let rules = rules();
    for _ in 0..100 {
        let (mut gauge, mut weather) = (Gauge::default(), Weather::new());
        let mut since = None;
        for _ in 0..300 {
            let reading = weather.next(&mut dice);
            gauge.read(reading, &rules);
            let now = weather.now.at_ms;
            if gauge.danger() == Some(Danger::None) {
                since = since.or(Some(now));
            } else {
                since = None;
            }
            // After a gap nobody knows what happened meanwhile, so it may say
            // less than this, but never more.
            let longest = since.map_or(0, |s| now - s);
            assert!(gauge.quiet_ms(now) <= longest);
        }
    }
}

// ------------------------------------------------------ one after the other

/// A stop as an outsider sees it.
#[derive(Debug, Clone)]
struct Seen {
    id: JobId,
    asked_ms: u64,
    grace_secs: u32,
    takes_ms: u64,
    gone_ms: Option<u64>,
    /// Since when nobody waits for it any more, although it is still there.
    /// When things calm down a little there is more time, and we wait again.
    given_up_ms: Option<u64>,
}

fn patience_ms(pressure: u64) -> u64 {
    if pressure >= 4 { 10 * SECOND } else { MINUTE }
}

/// What to do now, worked out from everything that has happened so far.
fn act_by_hand(
    now_ms: u64,
    tape: &Tape,
    stops: &[Seen],
    candidates: &[Candidate],
    rules: &Rules,
) -> Act {
    let Some(last) = tape.0.last() else {
        return Act::Nothing;
    };
    let critical = last.pressure >= 4;
    let patience = patience_ms(last.pressure);
    let mut under_way = stops.iter().filter(|s| s.gone_ms.is_none());
    if let Some(s) = under_way.find(|s| now_ms - s.asked_ms < patience) {
        return if critical && s.grace_secs > 3 {
            Act::Hurry {
                id: s.id,
                grace_secs: 3,
            }
        } else {
            Act::Nothing
        };
    }
    // Memory comes back only after a while. If it never does, count from when
    // we gave up waiting.
    let fresh = stops
        .iter()
        .filter_map(|s| match (s.given_up_ms, s.gone_ms) {
            (Some(then), _) => Some((then, then)),
            (None, Some(gone)) => Some((gone + 10 * SECOND, gone)),
            (None, None) => None,
        })
        .max()
        .map_or(Fresh::default(), |(from_ms, decided_ms)| Fresh {
            from_ms,
            decided_ms,
        });
    let grace_secs = if critical { 3 } else { 10 };
    if !critical && !tape.lasts(fresh, rules) {
        return Act::Nothing;
    }
    match pick_by_hand(candidates, rules) {
        Some(id) => Act::Stop { id, grace_secs },
        None => Act::Nothing,
    }
}

#[test]
fn stops_come_one_after_the_other() {
    let mut dice = Dice(8);
    let rules = rules();
    let (mut stopped, mut hurried, mut gave_up_waiting) = (0, 0, 0);
    for round in 0..150 {
        let (mut gauge, mut tape, mut weather) =
            (Gauge::default(), Tape::default(), Weather::new());
        let mut stopper = Stopper::default();
        let mut stops: Vec<Seen> = Vec::new();
        for second in 0..300 {
            let reading = weather.next(&mut dice);
            let now = weather.now.at_ms;
            gauge.read(reading, &rules);
            tape.read(reading);
            for s in stops.iter_mut().filter(|s| s.gone_ms.is_none()) {
                if now - s.asked_ms >= s.takes_ms {
                    s.gone_ms = Some(now);
                } else if now - s.asked_ms < patience_ms(weather.now.pressure) {
                    s.given_up_ms = None;
                } else {
                    s.given_up_ms = s.given_up_ms.or(Some(now));
                }
            }
            let under_way: Vec<Stopping> = stops
                .iter()
                .filter(|s| s.gone_ms.is_none())
                .map(|s| Stopping {
                    id: s.id,
                    for_ms: now - s.asked_ms,
                    grace_secs: Some(s.grace_secs),
                })
                .collect();
            let mut candidates = some_candidates(&mut dice, now);
            for c in &mut candidates {
                c.id += 10 * second;
            }
            let expected = act_by_hand(now, &tape, &stops, &candidates, &rules);
            let act = stopper.next(now, &mut gauge, &under_way, &candidates, &rules);
            let tail = tape.tail();
            assert_eq!(act, expected, "{round}, {second}: {stops:#?} {tail:#?}");
            match act {
                Act::Nothing => {}
                Act::Hurry { id, grace_secs } => {
                    hurried += 1;
                    for s in stops.iter_mut().filter(|s| s.id == id) {
                        s.grace_secs = grace_secs;
                    }
                }
                Act::Stop { id, grace_secs } => {
                    stopped += 1;
                    gave_up_waiting += usize::from(!under_way.is_empty());
                    stops.push(Seen {
                        id,
                        asked_ms: now,
                        grace_secs,
                        takes_ms: dice.of(&[0, 1, 5, 9, 20, 59, 61, 200]) * SECOND,
                        gone_ms: None,
                        given_up_ms: None,
                    });
                }
            }
        }
    }
    assert!(stopped > 500, "{stopped} stopped");
    assert!(hurried > 20, "{hurried} hurried");
    assert!(gave_up_waiting > 50, "{gave_up_waiting} did not wait");
}

// ------------------------------------------------- how many use the GPU

/// The rules for the number of GPU jobs, one line for each sentence.
#[derive(Debug, Clone)]
struct ByHand {
    most: u32,
    crashes: Vec<i64>,
    last_crash: Option<i64>,
    held: bool,
    os: String,
}

impl ByHand {
    fn new() -> Self {
        ByHand {
            most: 4,
            crashes: Vec::new(),
            last_crash: None,
            held: false,
            os: String::new(),
        }
    }

    fn restarted(&mut self, lost: u32, os: &str, now: i64) {
        if lost > 1 {
            self.most = self.most.min(lost - 1);
        }
        if lost > 0 {
            self.last_crash = Some(now);
            self.crashes.push(now);
            self.crashes.retain(|c| now - c < DAY_SECS);
            self.held |= self.crashes.len() >= 2;
        }
        if self.os != os {
            self.most = 4;
            self.os = os.into();
        }
    }

    fn resume(&mut self, forget: bool) {
        if forget {
            self.most = 4;
            self.last_crash = None;
        }
        if forget || self.held {
            self.crashes.clear();
        }
        self.held = false;
    }

    fn is_within_a_day(&self, now: i64) -> bool {
        self.last_crash.is_some_and(|c| now - c < DAY_SECS)
    }

    fn allowed(&self, now: i64, fixed: Option<u32>) -> Allowed {
        if self.held {
            Allowed::Held
        } else if self.is_within_a_day(now) {
            Allowed::OneForNow {
                until: self.last_crash.unwrap_or(0) + DAY_SECS,
            }
        } else {
            Allowed::Slots(fixed.unwrap_or(self.most))
        }
    }
}

#[test]
fn the_number_of_gpu_jobs_follows_what_the_machine_survives() {
    let mut dice = Dice(9);
    let (mut held, mut one, mut four) = (0, 0, 0);
    for round in 0..400 {
        let (mut book, mut hand) = (Book::default(), ByHand::new());
        let mut rules = rules();
        let mut now = 1_800_000_000;
        book.on_start(0, "25A9", now, &rules);
        hand.restarted(0, "25A9", now);
        for step in 0..150 {
            now += dice.between(0, 4 * 3_600) as i64;
            let what = dice.below(12);
            match what {
                0..=2 => {
                    let os = if dice.one_in(6) { "26C1" } else { "25A9" };
                    let lost = dice.below(7) as u32;
                    book.on_start(lost, os, now, &rules);
                    hand.restarted(lost, os, now);
                }
                3 => {
                    let forget = dice.one_in(2);
                    book.resume(forget);
                    hand.resume(forget);
                }
                4 => rules.gpu_slots = dice.one_in(3).then_some(3),
                _ => {}
            }
            let allowed = book.allowed(now, &rules);
            assert_eq!(
                allowed,
                hand.allowed(now, rules.gpu_slots),
                "round {round}, step {step}, {what}: {book:?} {hand:?}"
            );
            held += usize::from(allowed == Allowed::Held);
            one += usize::from(matches!(allowed, Allowed::OneForNow { .. }));
            four += usize::from(allowed == Allowed::Slots(4));
        }
    }
    assert!(held > 100 && one > 100 && four > 100, "{held} {one} {four}");
}

// ------------------------------------------------- a machine for some hours

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Waits,
    Runs,
    Stops { asked_ms: u64, grace_secs: u32 },
    Over,
}

/// A job as it really is. The scheduler sees only a part of this.
#[derive(Clone, Debug)]
struct Job {
    facts: Facts,
    /// What it will use in the end, whatever it has asked for.
    peak_mb: u64,
    mb_a_second: u64,
    lasts_ms: u64,
    /// So long after it was asked to, it stops.
    hangs_ms: u64,
    stage: Stage,
    queued_ms: u64,
    /// Stopped for the second time: not before the machine is calm for longer.
    needs_calm: bool,
    started_ms: u64,
    asked_mb: u64,
    held_mb: u64,
    used_mb: u64,
    mem_kept_ms: Option<u64>,
    shares_kept_ms: Option<u64>,
    outside_since_ms: Option<u64>,
}

impl Job {
    fn is_there(&self) -> bool {
        matches!(self.stage, Stage::Runs | Stage::Stops { .. })
    }

    /// Longer than a stop may take when things are bad, but not very bad.
    fn is_stuck(&self, now_ms: u64) -> bool {
        matches!(self.stage, Stage::Stops { asked_ms, .. } if now_ms - asked_ms >= MINUTE)
    }

    fn grow(&mut self) {
        if self.used_mb < self.peak_mb {
            self.used_mb = self.peak_mb.min(self.used_mb + self.mb_a_second);
        }
    }

    fn was_stopped(&mut self, now_ms: u64, rules: &Rules) {
        self.facts.memory_stops += 1;
        let too_big = self.used_mb > rules.most_mb();
        if too_big || self.facts.memory_stops >= rules.max_memory_stops {
            self.stage = Stage::Over;
        } else {
            let again = (self.used_mb * 11 / 10).min(rules.most_mb());
            self.facts.need_mb = self.facts.need_mb.max(again);
            self.facts.least_mb = self.facts.need_mb;
            self.queued_ms = now_ms;
            self.needs_calm = self.facts.memory_stops >= 2;
            self.stage = Stage::Waits;
        }
        self.used_mb = 0;
    }
}

/// Everything above the line in `tick` is the world, everything below is what
/// a scheduler does with the real rules.
struct Machine {
    dice: Dice,
    rules: Rules,
    now_ms: u64,
    jobs: Vec<Job>,
    outside_mb: u64,
    outside_goal_mb: u64,
    swap_mb: u64,
    pages_back: u64,
    gpu_slots: u32,
    /// These two are lost in every crash, the rest is in the ledger.
    gauge: Gauge,
    stopper: Stopper,
    back_ms: u64,
    last_place: i64,
    must_calm_down: bool,
    started: usize,
    stopped: usize,
    waited_for_none: usize,
}

const GPU_LIMIT_MB: u64 = 38_400;

impl Machine {
    fn new(seed: u64, order: Vec<(&'static str, Rule)>) -> Self {
        Machine {
            dice: Dice(seed),
            rules: Rules { order, ..rules() },
            now_ms: HOUR,
            jobs: Vec::new(),
            outside_mb: 0,
            outside_goal_mb: 0,
            swap_mb: 5_000,
            pages_back: 0,
            gpu_slots: 3,
            gauge: Gauge::default(),
            stopper: Stopper::default(),
            back_ms: 0,
            last_place: 0,
            must_calm_down: false,
            started: 0,
            stopped: 0,
            waited_for_none: 0,
        }
    }

    fn submit(&mut self, submitter: &str, need_mb: u64, lasts_ms: u64) -> &mut Job {
        let id = self.jobs.len() as JobId + 1;
        self.jobs.push(Job {
            facts: Facts {
                id,
                level: Level::Normal,
                folder: "/work".into(),
                submitter: submitter.into(),
                need_mb,
                least_mb: need_mb,
                uses_gpu: false,
                shares: Shares::new(),
                can_stop: true,
                waited_ms: 0,
                line_no: id,
                place: None,
                passed_over: 0,
                memory_stops: 0,
                held: false,
            },
            peak_mb: need_mb,
            mb_a_second: 1_000,
            lasts_ms,
            hangs_ms: 0,
            stage: Stage::Waits,
            queued_ms: self.now_ms,
            needs_calm: false,
            started_ms: 0,
            asked_mb: need_mb,
            held_mb: 0,
            used_mb: 0,
            mem_kept_ms: None,
            shares_kept_ms: None,
            outside_since_ms: None,
        });
        self.jobs.last_mut().expect("just added")
    }

    fn there(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|j| j.is_there())
    }

    fn waiting(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|j| j.stage == Stage::Waits)
    }

    fn available_mb(&self) -> u64 {
        let ours: u64 = self.there().map(|j| j.used_mb).sum();
        self.rules.total_mb.saturating_sub(self.outside_mb + ours)
    }

    fn reading(&self) -> Reading {
        Reading {
            at_ms: self.now_ms,
            available_mb: self.available_mb(),
            pressure: match self.available_mb() {
                0..1_000 => 4,
                1_000..5_000 => 2,
                _ => 1,
            },
            pages_back: self.pages_back,
            swap_mb: self.swap_mb,
        }
    }

    fn tick(&mut self) {
        self.now_ms += SECOND;
        self.live();
        if self.now_ms < self.back_ms {
            return;
        }
        // ---------------------------------------------------------- the line
        self.gauge.read(Some(self.reading()), &self.rules);
        for job in self.jobs.iter_mut().filter(|j| j.is_there()) {
            if job.used_mb > job.held_mb {
                job.held_mb = job.used_mb * 11 / 10;
            }
        }
        self.stop_if_it_must_be();
        self.start_what_fits();
    }

    fn live(&mut self) {
        let step = self.outside_mb.abs_diff(self.outside_goal_mb).min(400);
        if self.outside_mb < self.outside_goal_mb {
            self.outside_mb += step;
        } else {
            self.outside_mb -= step;
        }
        let now = self.now_ms;
        for job in &mut self.jobs {
            match job.stage {
                Stage::Runs if now - job.started_ms >= job.lasts_ms => {
                    job.stage = Stage::Over;
                    job.used_mb = 0;
                }
                Stage::Runs => job.grow(),
                Stage::Stops { asked_ms, .. } if now - asked_ms >= job.hangs_ms => {
                    job.was_stopped(now, &self.rules);
                }
                _ => {}
            }
        }
        if self.available_mb() < 5_000 {
            self.swap_mb += 100;
            self.pages_back += 60_000;
        }
    }

    /// All that the scheduler has not written down is gone.
    fn crash(&mut self) {
        self.gauge = Gauge::default();
        self.stopper = Stopper::default();
        for job in &mut self.jobs {
            job.outside_since_ms = None;
        }
        self.back_ms = self.now_ms + self.dice.between(1, 20) * SECOND;
    }

    fn stop_if_it_must_be(&mut self) {
        let now = self.now_ms;
        let under_way: Vec<Stopping> = self
            .there()
            .filter_map(|j| match j.stage {
                Stage::Stops {
                    asked_ms,
                    grace_secs,
                } => Some(Stopping {
                    id: j.facts.id,
                    for_ms: now - asked_ms,
                    grace_secs: Some(grace_secs),
                }),
                _ => None,
            })
            .collect();
        let candidates: Vec<Candidate> = self
            .there()
            .filter(|j| j.stage == Stage::Runs && j.facts.can_stop && !j.facts.uses_gpu)
            .map(|j| Candidate {
                id: j.facts.id,
                level: j.facts.level,
                asked_mb: j.asked_mb,
                used_mb: j.used_mb,
                memory_stops: j.facts.memory_stops,
                started_ms: j.started_ms,
            })
            .collect();
        let rules = &self.rules;
        let act = self
            .stopper
            .next(now, &mut self.gauge, &under_way, &candidates, rules);
        let (Act::Stop { id, grace_secs } | Act::Hurry { id, grace_secs }) = act else {
            return;
        };
        let job = &mut self.jobs[id as usize - 1];
        if let Act::Hurry { .. } = act {
            assert!(matches!(job.stage, Stage::Stops { .. }));
        } else {
            assert!(job.facts.can_stop && !job.facts.uses_gpu, "{job:?}");
            assert_eq!(job.stage, Stage::Runs);
            let patience = patience_ms(self.gauge.last().expect("just read").pressure);
            assert!(
                under_way.iter().all(|s| s.for_ms >= patience),
                "{under_way:?}"
            );
            self.stopped += 1;
            self.waited_for_none += usize::from(!under_way.is_empty());
            self.must_calm_down = true;
            job.stage = Stage::Stops {
                asked_ms: now,
                grace_secs,
            };
        }
    }

    fn situation(&self) -> Situation {
        let now_ms = self.now_ms;
        let calm_ms = self.gauge.calm_ms(now_ms);
        Situation {
            now_ms,
            available_mb: self.available_mb(),
            waiting: self
                .waiting()
                .map(|j| Waiting {
                    facts: Facts {
                        waited_ms: now_ms - j.queued_ms,
                        ..j.facts.clone()
                    },
                    hold: j.needs_calm.then_some(Hold::Calm {
                        left_ms: self.rules.calm_second_ms.saturating_sub(calm_ms),
                    }),
                    mem_kept_ms: j.mem_kept_ms,
                    shares_kept_ms: j.shares_kept_ms,
                    outside_ms: j.outside_since_ms.map_or(0, |at| now_ms - at),
                })
                .collect(),
            active: self
                .there()
                .map(|j| Active {
                    id: j.facts.id,
                    uses_gpu: j.facts.uses_gpu,
                    shares: j.facts.shares.clone(),
                    held_mb: j.held_mb,
                    used_mb: j.used_mb,
                    started_ms: j.started_ms,
                    stuck: j.is_stuck(now_ms),
                })
                .collect(),
            gpu: Gpu {
                slots: self.gpu_slots,
                limit_mb: Some(GPU_LIMIT_MB),
                closed: false,
                unknown: false,
                left_behind_mb: 0,
                left_behind: Vec::new(),
            },
            rules: self.rules.clone(),
        }
    }

    fn start_what_fits(&mut self) {
        let quiet_ms = self.gauge.quiet_ms(self.now_ms);
        let calm_ms = self.gauge.calm_ms(self.now_ms);
        if quiet_ms >= self.rules.calm_ms {
            self.must_calm_down = false;
        }
        for job in self.jobs.iter_mut().filter(|j| j.needs_calm) {
            job.needs_calm = calm_ms < self.rules.calm_second_ms;
            job.queued_ms = self.now_ms;
        }
        let nothing_wrong = self.gauge.danger() == Some(Danger::None);
        if self.must_calm_down || !nothing_wrong || !self.gauge.may_start() {
            return;
        }
        self.give_places();
        while self.waiting().next().is_some() {
            let s = self.situation();
            let plan = s.plan();
            for job in &mut self.jobs {
                let id = job.facts.id;
                if plan.shares_for.contains(&id) {
                    job.shares_kept_ms.get_or_insert(s.now_ms);
                }
                if plan.mem_for == Some(id) {
                    job.mem_kept_ms.get_or_insert(s.now_ms);
                }
            }
            for (id, waits) in &plan.line {
                let since = &mut self.jobs[*id as usize - 1].outside_since_ms;
                let is_outside = |w: &Wait| matches!(w, Wait::Memory { outside: true, .. });
                let outside = waits.iter().any(is_outside);
                *since = outside.then(|| since.unwrap_or(s.now_ms));
            }
            for &id in &plan.passes {
                self.jobs[id as usize - 1].facts.passed_over += 1;
            }
            let Some(id) = plan.start else { return };
            self.start(id, &s);
        }
    }

    fn give_places(&mut self) {
        let facts: Vec<Facts> = self.waiting().map(|j| j.facts.clone()).collect();
        for (id, place) in seats(&facts, self.last_place) {
            self.jobs[id as usize - 1].facts.place = Some(place);
            self.last_place = self.last_place.max(place);
        }
    }

    fn start(&mut self, id: JobId, s: &Situation) {
        let job = &mut self.jobs[id as usize - 1];
        let need = job.facts.need_mb;
        assert_eq!(job.stage, Stage::Waits);
        assert!(signed(need) <= s.room(), "{id} does not fit: {s:#?}");
        for (name, &wants) in &job.facts.shares {
            let mut sum = wants;
            for a in &s.active {
                sum += a.shares.get(name).copied().unwrap_or(0);
            }
            assert!(sum <= s.rules.shares[name], "{name}: {s:#?}");
        }
        if job.facts.shares.contains_key("gpu") {
            let there = s.active.iter().filter(|a| a.shares.contains_key("gpu"));
            assert!(there.count() < self.gpu_slots as usize, "{s:#?}");
            assert!(s.using_gpu().all(|a| !a.stuck), "{s:#?}");
        }
        if job.facts.uses_gpu && s.using_gpu().count() > 0 {
            let taken: i64 = s.using_gpu().map(takes).sum();
            assert!(taken + signed(need) <= signed(GPU_LIMIT_MB), "{s:#?}");
        }
        job.stage = Stage::Runs;
        job.started_ms = self.now_ms;
        job.asked_mb = need;
        job.held_mb = need;
        job.used_mb = 0;
        job.facts.passed_over = 0;
        job.mem_kept_ms = None;
        job.shares_kept_ms = None;
        self.started += 1;
    }

    fn submit_something(&mut self) {
        let submitter = self.dice.of(&["ann", "ben", "cleo"]);
        let need_mb = if self.dice.one_in(8) {
            self.dice.between(25, 38) * 1_000
        } else {
            self.dice.between(1, 24) * 500
        };
        let lasts_ms = if self.dice.one_in(15) {
            HOUR
        } else {
            self.dice.between(10, 400) * SECOND
        };
        let level = self.dice.of(Level::ALL);
        let uses_gpu = self.dice.one_in(3);
        let shares = some_shares(&mut self.dice, uses_gpu);
        let can_stop = !self.dice.one_in(4);
        // One in five takes far more than it has said, as fast as a real one.
        let share = self.dice.of(&[50, 80, 100, 100, 170]);
        let mb_a_second = self.dice.of(&[100, 700, 5_000]);
        let hangs_ms = self.dice.of(&[0, 2, 9, 11, 45, 200, 900]) * SECOND;
        let job = self.submit(submitter, need_mb, lasts_ms);
        job.facts.level = level;
        job.facts.uses_gpu = uses_gpu;
        job.facts.shares = shares;
        job.facts.can_stop = can_stop;
        job.peak_mb = need_mb * share / 100;
        job.mb_a_second = mb_a_second;
        job.hangs_ms = hangs_ms;
    }

    fn all_are_over(&self) -> bool {
        self.jobs.iter().all(|j| j.stage == Stage::Over)
    }
}

/// Hours with everything that can go wrong. `start` and `stop_if_it_must_be`
/// look at every single step.
fn a_bad_day(seed: u64, order: Vec<(&'static str, Rule)>) -> Machine {
    WHIM.set(seed);
    let mut m = Machine::new(seed, order);
    for second in 1..=2 * 3_600 {
        m.tick();
        if m.dice.one_in(70) && m.waiting().count() < 10 {
            m.submit_something();
        }
        if m.dice.one_in(300) {
            m.outside_goal_mb = m.dice.between(0, 60) * 500;
        }
        if second % 3_600 == 0 {
            m.crash();
        }
    }
    // Then the others go home, and all that is left has to get its turn.
    m.outside_goal_mb = 0;
    let mut left_ms: u64 = m.jobs.iter().map(|j| 3 * j.lasts_ms + 30 * MINUTE).sum();
    while !m.all_are_over() {
        m.tick();
        assert!(left_ms > 0, "it never gets its turn: {:#?}", m.situation());
        left_ms = left_ms.saturating_sub(SECOND);
    }
    m
}

#[test]
fn a_bad_day_breaks_no_promise_with_the_orders_of_the_configuration() {
    let (mut started, mut stopped, mut waited_for_none) = (0, 0, 0);
    for (seed, order) in (100..).zip(written_orders()) {
        let m = a_bad_day(seed, order);
        started += m.started;
        stopped += m.stopped;
        waited_for_none += m.waited_for_none;
    }
    assert!(started > 100 && stopped > 10, "{started} {stopped}");
    assert!(waited_for_none > 0);
}

#[test]
fn a_bad_day_breaks_no_promise_with_senseless_orders() {
    let mut stopped = 0;
    for (seed, whim) in (200..).zip(WHIMS.iter().chain(&WHIMS)) {
        stopped += a_bad_day(seed, vec![*whim]).stopped;
    }
    assert!(stopped > 10, "{stopped}");
}

/// Small jobs keep coming, so that without a rule the big one never finds
/// room. How long does it wait, and how long did it have to at most?
fn wait_among_small_ones(
    seed: u64,
    order: Vec<(&'static str, Rule)>,
    uses_gpu: bool,
    (old_mb, old_ms): (u64, u64),
) -> (u64, u64) {
    const LONGEST: u64 = 300 * SECOND;
    let big_mb = 30_000;
    let mut m = Machine::new(seed, order);
    let on_gpu = |job: &mut Job, share: u32| {
        job.facts.uses_gpu = true;
        job.facts.shares.insert("gpu".into(), share);
    };
    let old = m.submit("dora", old_mb, old_ms);
    if uses_gpu {
        on_gpu(old, 25);
    }
    let mut big = None;
    for second in 1.. {
        m.tick();
        if m.waiting().count() < 6 && m.dice.one_in(15) {
            let submitter = m.dice.of(&["ann", "ben", "cleo", "dora"]);
            let need_mb = m.dice.between(2, 16) * 500;
            let lasts_ms = m.dice.between(20 * SECOND, LONGEST);
            let share = m.dice.of(&[0, 0, 0, 10, 40, 50]);
            let license = m.dice.below(3) as u32;
            let job = m.submit(submitter, need_mb, lasts_ms);
            if share > 0 {
                on_gpu(job, share);
            }
            if license > 0 {
                job.facts.shares.insert("license".into(), license);
            }
        }
        if second == 600 {
            let job = m.submit("eve", big_mb, HOUR);
            job.facts.shares.insert("license".into(), 2);
            if uses_gpu {
                on_gpu(job, 60);
            }
            big = Some(job.facts.id as usize - 1);
        }
        if second % 3_600 == 0 {
            m.crash();
        }
        if let Some(big) = big
            && m.jobs[big].stage == Stage::Runs
        {
            let waited = m.jobs[big].started_ms - m.jobs[big].queued_ms;
            // After a quarter of an hour the rule holds. Then the old job, if
            // both do not fit together. Then the small ones that were let in
            // meanwhile: once for its shares, and once for memory.
            let room = if uses_gpu { GPU_LIMIT_MB } else { 40_000 };
            let old_left = (HOUR + old_ms).saturating_sub(m.jobs[big].queued_ms);
            let old_ms = if big_mb + old_mb > room { old_left } else { 0 };
            let bound = old_ms.max(15 * MINUTE) + 2 * LONGEST + MINUTE;
            return (waited, bound);
        }
        assert!(second < 6 * 3_600, "{:#?}", m.situation());
    }
    unreachable!("the loop has no other end")
}

#[test]
fn a_big_job_gets_its_turn_with_every_order_of_the_configuration() {
    let mut longest = 0;
    for uses_gpu in [false, true] {
        for old in [(8_000, 5 * HOUR), (15_000, HOUR)] {
            for (seed, order) in (300..).zip(written_orders()) {
                let names: Vec<&str> = order.iter().map(|(name, _)| *name).collect();
                let (waited, bound) = wait_among_small_ones(seed, order, uses_gpu, old);
                assert!(
                    waited <= bound,
                    "{names:?}, gpu: {uses_gpu}, {old:?}: {waited} of {bound} ms"
                );
                longest = longest.max(waited);
            }
        }
    }
    assert!(longest > 5 * MINUTE, "nobody was in its way: {longest} ms");
}

#[test]
fn a_big_job_gets_its_turn_although_other_programs_breathe() {
    let mut m = Machine::new(400, RULES.to_vec());
    let mut big = None;
    for second in 1..=4 * 3_600 {
        // Every other minute the big one would just fit if it were alone. In
        // the minutes between, 1 MB is missing.
        m.outside_mb = 2_000 + second / 60 % 2;
        m.outside_goal_mb = m.outside_mb;
        m.tick();
        if m.waiting().count() < 6 && m.dice.one_in(15) {
            let submitter = m.dice.of(&["ann", "ben", "cleo"]);
            let need_mb = m.dice.between(2, 16) * 500;
            let lasts_ms = m.dice.between(200, 300) * SECOND;
            m.submit(submitter, need_mb, lasts_ms);
        }
        if second == 600 {
            let job = m.submit("eve", 38_000, HOUR);
            big = Some(job.facts.id as usize - 1);
        }
        if big.is_some_and(|big| m.jobs[big].stage == Stage::Runs) {
            return;
        }
    }
    panic!("none of the small ones takes 5 minutes, but it has waited for hours");
}

/// Whatever else waits and in whatever order: on an empty machine something
/// starts, or nothing could start even if it were alone.
#[test]
fn an_empty_machine_does_not_stay_empty() {
    let mut dice = Dice(10);
    let mut started = 0;
    for _ in 0..10_000 {
        let mut s = some_situation(&mut dice);
        s.active.clear();
        s.gpu.closed = false;
        s.gpu.unknown = false;
        s.gpu.left_behind_mb = 0;
        s.gpu.left_behind.clear();
        for w in &mut s.waiting {
            w.outside_ms = 5 * MINUTE;
        }
        let there_is = |w: &Waiting| {
            let mut shares = w.facts.shares.iter();
            shares.all(|(name, share)| *share <= s.rules.shares[name])
        };
        let someone_could = s
            .waiting
            .iter()
            .any(|w| w.hold.is_none() && !s.short_of_memory(w) && there_is(w));
        if s.plan().start.is_none() && someone_could {
            // Only whoever has failed to start keeps what it has, for seconds.
            let failed = |w: &&mut Waiting| w.hold == Some(Hold::Backoff);
            let kept = |w: &Waiting| w.mem_kept_ms.or(w.shares_kept_ms).is_some();
            assert!(s.waiting.iter_mut().any(|w| failed(&w) && kept(w)));
            s.waiting.iter_mut().filter(failed).for_each(|w| {
                (w.mem_kept_ms, w.shares_kept_ms) = (None, None);
            });
        }
        assert_eq!(s.plan().start.is_some(), someone_could, "{s:#?}");
        started += usize::from(someone_could);
    }
    assert!(started > 5_000, "{started}");
}

// ----------------------------------------------- on the limit, and beside it

fn waits(id: JobId, need_mb: u64) -> Waiting {
    Waiting {
        facts: Facts {
            id,
            level: Level::Normal,
            folder: "/work".into(),
            submitter: format!("{id}"),
            need_mb,
            least_mb: need_mb,
            uses_gpu: false,
            shares: Shares::new(),
            can_stop: true,
            waited_ms: 0,
            line_no: id,
            place: Some(id),
            passed_over: 0,
            memory_stops: 0,
            held: false,
        },
        hold: None,
        mem_kept_ms: None,
        shares_kept_ms: None,
        outside_ms: 0,
    }
}

fn waits_long(id: JobId, need_mb: u64) -> Waiting {
    let mut w = waits(id, need_mb);
    w.facts.waited_ms = 15 * MINUTE;
    w
}

fn runs(id: JobId, mb: u64) -> Active {
    Active {
        id,
        uses_gpu: false,
        shares: Shares::new(),
        held_mb: mb,
        used_mb: mb,
        started_ms: 0,
        stuck: false,
    }
}

/// Jobs can have 40 GB, less what the running ones use.
fn at_ten(waiting: Vec<Waiting>, active: Vec<Active>) -> Situation {
    let used: u64 = active.iter().map(|a| a.used_mb).sum();
    Situation {
        now_ms: 10 * HOUR,
        available_mb: 47_000 - used,
        waiting,
        active,
        gpu: Gpu {
            slots: 2,
            limit_mb: Some(GPU_LIMIT_MB),
            closed: false,
            unknown: false,
            left_behind_mb: 0,
            left_behind: Vec::new(),
        },
        rules: rules(),
    }
}

/// The same, but all of them use the GPU, with shares that are never short.
fn at_ten_on_gpu(waiting: Vec<Waiting>, active: Vec<Active>) -> Situation {
    let mut s = at_ten(waiting, active);
    for w in &mut s.waiting {
        w.facts.uses_gpu = true;
        w.facts.shares = shares(&[("gpu", 25)]);
    }
    for a in &mut s.active {
        a.uses_gpu = true;
        a.shares = shares(&[("gpu", 25)]);
    }
    s
}

#[test]
fn numbers_for_a_machine_with_64_gb() {
    let r = Rules::for_machine(65_536, 1_000_000);
    assert_eq!(r.reserve_mb, 65_536 * 15 / 100);
    assert_eq!(r.danger_line_mb, 65_536 * 15 / 100);
    assert_eq!(r.most_mb(), 65_536 - r.reserve_mb);
    assert_eq!((r.big_job_wait_ms, r.big_job_passes), (15 * MINUTE, 5));
    assert_eq!((r.page_rate_yellow, r.page_rate_red), (10_000, 50_000));
    assert_eq!((r.swap_growth_yellow_mb(), r.swap_growth_mb), (256, 1_024));
    assert_eq!((r.stop_grace_secs, r.stop_grace_critical_secs), (10, 3));
    assert_eq!(
        (r.stuck_after_ms, r.stuck_after_critical_ms),
        (MINUTE, 10 * SECOND)
    );
    assert_eq!(r.settle_ms, 10 * SECOND);
    assert_eq!((r.calm_ms, r.calm_second_ms), (30 * SECOND, 5 * MINUTE));
    assert_eq!((r.max_memory_stops, r.max_interruptions), (3, 3));
    assert_eq!((r.max_start_failures, r.start_timeout_ms), (3, 30 * SECOND));
    assert_eq!(r.over_request_percent, 25);
    assert_eq!((r.gpu_leak_mb, r.gpu_leak_after_ms), (4_096, 10 * MINUTE));
    assert_eq!((r.gpu_crash_hold, r.long_run_ms), (2, 12 * HOUR));
    assert!(!r.gpu_auto_stop && r.gpu_slots.is_none() && r.gpu_mem_limit_mb.is_none());
}

#[test]
fn a_small_disk_keeps_a_tenth_free_and_a_big_one_40_gb() {
    let least = |disk_mb| Rules::for_machine(65_536, disk_mb).disk_min_mb;
    assert_eq!(least(1_000 * 1_024), 40 * 1_024);
    assert_eq!(least(400 * 1_024), 40 * 1_024);
    assert_eq!(least(400 * 1_024 - 10), 40 * 1_024 - 1);
    assert_eq!(least(250 * 1_024), 25 * 1_024);
}

#[test]
fn one_mb_more_than_there_is_does_not_fit() {
    for (need_mb, starts) in [(30_000, true), (30_001, false)] {
        let mut s = at_ten(vec![waits(1, need_mb)], vec![runs(9, 10_000)]);
        assert_eq!(s.plan().start.is_some(), starts, "{need_mb}");
        // It has not taken its memory yet, but it will.
        s.active[0].used_mb = 1;
        s.available_mb = 47_000 - 1;
        assert_eq!(s.plan().start.is_some(), starts, "{need_mb}");
    }
}

#[test]
fn memory_is_kept_free_from_the_15th_minute_or_the_fifth_that_passes() {
    for (waited_ms, passed_over, kept) in [
        (15 * MINUTE - 1, 4, false),
        (15 * MINUTE, 0, true),
        (0, 5, true),
    ] {
        let mut s = at_ten(
            vec![waits(1, 35_000), waits(2, 1_000)],
            vec![runs(9, 10_000)],
        );
        s.waiting[0].facts.waited_ms = waited_ms;
        s.waiting[0].facts.passed_over = passed_over;
        assert_eq!(
            s.plan().mem_for.is_some(),
            kept,
            "{waited_ms} {passed_over}"
        );
        for job in &mut s.waiting {
            job.facts.shares = shares(&[("license", 2)]);
        }
        s.active[0].shares = shares(&[("license", 2)]);
        let plan = s.plan();
        assert_eq!(
            (plan.shares_for.len(), plan.mem_for),
            (usize::from(kept), None),
            "{waited_ms} {passed_over}"
        );
    }
}

/// 40 GB in all, and the big one needs 30.
#[test]
fn small_ones_may_take_what_the_big_one_does_not_need() {
    for (old_mb, new_mb, small_mb, starts) in [
        // The big one fits beside the old one, to the last MB. It waits only
        // for the new one, so nobody else may come.
        (8_000, 2_001, 1, false),
        (10_000, 1, 1, false),
        // One more, and it has to wait for the old one in any case.
        (10_001, 0, 10_000, true),
        (10_001, 0, 10_001, false),
        (15_000, 0, 10_000, true),
        (15_000, 0, 10_001, false),
        (15_000, 4_000, 6_000, true),
        (15_000, 4_000, 6_001, false),
        // The new one has started because it goes first, and is too big to run
        // beside the big one. After it, the big one has to fit in.
        (8_000, 10_001, 2_000, true),
        (8_000, 10_001, 2_001, false),
    ] {
        let mut s = at_ten(
            vec![waits_long(1, 30_000), waits(2, small_mb)],
            vec![runs(8, old_mb), runs(9, new_mb)],
        );
        s.waiting[0].mem_kept_ms = Some(5 * HOUR);
        s.active[1].started_ms = 5 * HOUR;
        let plan = s.plan();
        assert_eq!(plan.mem_for, Some(1), "{old_mb} {new_mb} {small_mb}");
        let start = starts.then_some(2);
        assert_eq!(plan.start, start, "{old_mb} {new_mb} {small_mb}");
    }
}

#[test]
fn whoever_starts_when_we_begin_to_keep_memory_free_is_not_an_old_one() {
    for (started_ms, starts) in [(5 * HOUR - 1, true), (5 * HOUR, false)] {
        let mut s = at_ten(
            vec![waits_long(1, 30_000), waits(2, 5_000)],
            vec![runs(8, 8_000), runs(9, 5_000)],
        );
        s.waiting[0].mem_kept_ms = Some(5 * HOUR);
        s.active[0].started_ms = started_ms;
        assert_eq!(s.plan().start.is_some(), starts);
    }
}

#[test]
fn nothing_is_kept_free_if_our_own_jobs_are_not_in_the_way() {
    for (outside_mb, kept) in [(5_000, true), (5_001, false)] {
        let mut s = at_ten(
            vec![waits_long(1, 35_000), waits(2, 1_000)],
            vec![runs(8, 10_000)],
        );
        s.available_mb -= outside_mb;
        let plan = s.plan();
        assert_eq!(plan.mem_for.is_some(), kept);
        // It needs all there is, so until then nobody else may start.
        assert_eq!(plan.start.is_none(), kept);
        let outside = !kept;
        let short_mb = outside_mb + 5_000;
        assert_eq!(plan.line[0].1, [Wait::Memory { short_mb, outside }]);
    }
}

#[test]
fn what_cannot_be_stopped_does_not_count_as_ours() {
    let mut s = at_ten(vec![waits_long(1, 35_000)], vec![runs(8, 10_000)]);
    assert_eq!(s.plan().mem_for, Some(1));
    s.active[0].stuck = true;
    assert_eq!(s.plan().mem_for, None);
}

#[test]
fn our_own_job_that_does_not_stop_is_not_another_program() {
    let mut s = at_ten(vec![waits(1, 35_000)], vec![runs(8, 10_000)]);
    s.active[0].stuck = true;
    let wait = Wait::Memory {
        short_mb: 5_000,
        outside: false,
    };
    assert_eq!(s.plan().line[0].1, [wait]);
}

#[test]
fn a_job_that_has_to_wait_for_calm_gets_nothing_kept_free() {
    let mut s = at_ten(
        vec![waits_long(1, 35_000), waits(2, 20_000)],
        vec![runs(8, 15_000)],
    );
    assert_eq!(s.plan().start, None);
    s.waiting[0].hold = Some(Hold::Calm { left_ms: 1 });
    let plan = s.plan();
    assert_eq!((plan.start, plan.mem_for), (Some(2), None));
}

#[test]
fn only_a_job_that_came_later_passes() {
    for (line_no, passes) in [(1, vec![]), (3, vec![2])] {
        let mut s = at_ten(
            vec![waits(2, 35_000), waits(4, 1_000)],
            vec![runs(8, 10_000)],
        );
        s.waiting[1].facts.line_no = line_no;
        let plan = s.plan();
        assert_eq!((plan.start, plan.passes), (Some(4), passes));
    }
}

#[test]
fn whoever_lacks_only_the_gpu_minds_only_gpu_jobs() {
    let mut s = at_ten_on_gpu(vec![waits(1, 5_000), waits(2, 1_000)], vec![runs(8, 5_000)]);
    s.waiting[1].facts = waits(2, 1_000).facts;
    s.gpu.slots = 1;
    let plan = s.plan();
    assert_eq!((plan.start, plan.passes), (Some(2), vec![]));
}

/// The numbers of a machine with 64 GB, both limits written down.
#[test]
fn the_sum_on_the_gpu_counts_as_soon_as_there_are_two() {
    for (running_mb, need_mb, starts) in [
        (Some(26_000), 12_400, true),
        (Some(26_000), 12_401, false),
        (None, 40_000, true),
        (None, 40_001, false),
    ] {
        let active = running_mb.map(|mb| runs(8, mb)).into_iter().collect();
        let s = at_ten_on_gpu(vec![waits(1, need_mb)], active);
        assert_eq!(s.plan().start.is_some(), starts, "{running_mb:?} {need_mb}");
    }
}

#[test]
fn a_gpu_job_counts_with_what_it_asked_for_or_uses_whichever_is_more() {
    for (held_mb, used_mb) in [(26_000, 1_000), (20_000, 26_000)] {
        for (need_mb, starts) in [(12_400, true), (12_401, false)] {
            let mut s = at_ten_on_gpu(vec![waits(1, need_mb)], vec![runs(8, used_mb)]);
            s.active[0].held_mb = held_mb;
            let plan = s.plan();
            assert_eq!(plan.start.is_some(), starts, "{held_mb} {used_mb}");
        }
    }
}

#[test]
fn the_third_gpu_job_waits_for_a_slot() {
    let on_gpu = [runs(8, 1_000), runs(9, 1_000)];
    let mut s = at_ten_on_gpu(vec![waits(1, 1_000)], on_gpu[..1].to_vec());
    assert_eq!(s.plan().start, Some(1));
    s = at_ten_on_gpu(vec![waits(1, 1_000)], on_gpu.to_vec());
    let full = Wait::GpuSlots {
        slots: 2,
        by: vec![8, 9],
    };
    assert_eq!(s.plan().line[0].1, [full]);
    s.waiting[0].facts = waits(1, 1_000).facts;
    assert_eq!(s.plan().start, Some(1));
}

#[test]
fn shares_fit_exactly_or_not_at_all() {
    for (taken, wants, starts) in [(50, 50, true), (50, 51, false), (99, 1, true)] {
        let mut s = at_ten_on_gpu(vec![waits(1, 1_000)], vec![runs(8, 1_000)]);
        s.active[0].shares = shares(&[("gpu", taken)]);
        s.waiting[0].facts.shares = shares(&[("gpu", wants)]);
        assert_eq!(s.plan().start.is_some(), starts, "{taken} {wants}");
        // What a finished job has left behind takes as much.
        s.active.clear();
        s.gpu.left_behind = vec![(8, taken)];
        assert_eq!(s.plan().start.is_some(), starts, "{taken} {wants}");
    }
}

#[test]
fn one_gpu_job_at_a_time_if_nobody_knows_how_much_there_is() {
    let mut s = at_ten_on_gpu(vec![waits(1, 1_000)], vec![]);
    s.gpu.limit_mb = None;
    assert_eq!(s.plan().start, Some(1));
    s = at_ten_on_gpu(vec![waits(1, 1_000)], vec![runs(8, 1_000)]);
    s.gpu.limit_mb = None;
    assert_eq!(s.plan().start, None);
}

#[test]
fn a_rest_of_one_gb_counts_on_the_gpu() {
    for (left_behind_mb, starts) in [(1_023, true), (1_024, false)] {
        let mut s = at_ten_on_gpu(vec![waits(1, GPU_LIMIT_MB)], vec![]);
        s.gpu.left_behind_mb = left_behind_mb;
        assert_eq!(s.plan().start.is_some(), starts, "{left_behind_mb}");
    }
}

/// Two slots, 38.4 GB: one with 20 GB runs, one with 34 GB waits, and small
/// ones keep coming.
#[test]
fn small_gpu_jobs_stay_out_once_the_big_one_has_waited_long() {
    let mut s = at_ten_on_gpu(
        vec![waits(1, 34_000), waits(2, 6_000), waits(3, 4_400)],
        vec![runs(8, 20_000)],
    );
    // Enough memory, so that only the GPU matters.
    s.available_mb = 100_000;
    assert_eq!(s.plan().start, Some(2));
    s.waiting[0].facts.passed_over = 5;
    assert_eq!(s.plan().start, None, "the second slot is for the big one");
    s.gpu.slots = 3;
    let plan = s.plan();
    assert_eq!(
        (plan.start, plan.shares_for, plan.mem_for),
        (Some(3), BTreeSet::from([1]), None)
    );
    s.waiting[2].facts.need_mb = 4_401;
    assert_eq!(s.plan().start, None);
    s.gpu.slots = 2;
    s.waiting[2].facts = waits(3, 4_401).facts;
    assert_eq!(s.plan().start, Some(3), "it does not use the GPU");
}

#[test]
fn nothing_is_kept_free_for_gpu_jobs_that_may_not_start_at_all() {
    let mut s = at_ten_on_gpu(
        vec![waits_long(1, 35_000), waits(2, 20_000)],
        vec![runs(8, 15_000)],
    );
    s.waiting[1].facts = waits(2, 20_000).facts;
    s.waiting[0].mem_kept_ms = Some(9 * HOUR);
    let plan = s.plan();
    assert_eq!((plan.mem_for, plan.shares_for.len()), (None, 1));
    s.gpu.closed = true;
    let plan = s.plan();
    assert_eq!((plan.mem_for, plan.shares_for.len()), (None, 0));
    assert_eq!(plan.start, Some(2));
}

#[test]
fn nothing_is_kept_free_for_a_job_that_other_programs_keep_out() {
    // Even without our jobs only 25 GB would be there, and it needs 30.
    let mut s = at_ten_on_gpu(
        vec![waits_long(1, 30_000), waits(2, 9_000)],
        vec![runs(8, 10_000)],
    );
    s.available_mb -= 15_000;
    let plan = s.plan();
    assert_eq!((plan.mem_for, plan.shares_for.len()), (None, 0));
    assert_eq!(plan.start, Some(2));
}

#[test]
fn it_is_said_for_which_job_the_big_one_has_to_wait() {
    // 30 and 8 GB fit together. Only the 3 GB that came later are too much.
    let mut s = at_ten(
        vec![waits_long(1, 30_000)],
        vec![runs(8, 8_000), runs(9, 3_000)],
    );
    s.waiting[0].mem_kept_ms = Some(5 * HOUR);
    s.active[1].started_ms = 6 * HOUR;
    let plan = s.plan();
    assert_eq!(plan.mem_for, Some(1));
    assert_eq!(plan.after[&1], BTreeSet::from([9]));
}

/// One second after the other, on a machine with 47 GB.
struct Seconds {
    gauge: Gauge,
    now: Reading,
    rules: Rules,
}

impl Seconds {
    fn new() -> Self {
        let mut s = Seconds {
            gauge: Gauge::default(),
            now: Reading {
                at_ms: HOUR,
                available_mb: 20_000,
                pressure: 1,
                pages_back: 1_000_000,
                swap_mb: 9_000,
            },
            rules: rules(),
        };
        s.gauge.read(Some(s.now), &s.rules);
        s
    }

    fn next(&mut self, available_mb: u64, pressure: u64, pages: u64, swap_mb: u64) -> Danger {
        self.now.at_ms += SECOND;
        self.now.available_mb = available_mb;
        self.now.pressure = pressure;
        self.now.pages_back += pages;
        self.now.swap_mb += swap_mb;
        self.gauge.read(Some(self.now), &self.rules);
        self.gauge.danger().expect("there is a reading")
    }

    fn five(&mut self, available_mb: u64, pressure: u64, pages: u64, swap_mb: u64) -> Danger {
        for _ in 0..4 {
            let danger = self.next(available_mb, pressure, pages, swap_mb);
            assert!(danger < Danger::Red, "not before the fifth");
        }
        self.next(available_mb, pressure, pages, swap_mb)
    }
}

#[test]
fn yellow_begins_below_the_reserve() {
    assert_eq!(Seconds::new().next(7_000, 1, 0, 0), Danger::None);
    assert_eq!(Seconds::new().next(6_999, 1, 0, 0), Danger::Yellow);
}

#[test]
fn yellow_takes_three_fast_readings_and_a_warning() {
    let mut s = Seconds::new();
    assert_eq!(s.next(20_000, 2, 10_001, 0), Danger::None);
    assert_eq!(s.next(20_000, 2, 10_001, 0), Danger::None);
    assert_eq!(s.next(20_000, 2, 10_001, 0), Danger::Yellow);
    assert_eq!(s.next(20_000, 2, 10_000, 0), Danger::None, "not faster");
    assert_eq!(s.next(20_000, 2, 10_001, 0), Danger::None, "from the start");
    let mut s = Seconds::new();
    for _ in 0..9 {
        assert_eq!(s.next(20_000, 1, 40_000, 0), Danger::None, "no warning");
    }
}

#[test]
fn a_warning_after_two_fast_readings_is_yellow_at_the_third() {
    let mut s = Seconds::new();
    for _ in 0..60 {
        s.next(20_000, 1, 40_000, 0);
    }
    assert_eq!(s.next(20_000, 2, 40_000, 0), Danger::Yellow);
    assert!(!s.gauge.may_start());
}

#[test]
fn red_does_not_need_a_reading_every_second() {
    // A machine that is short of memory is slow, and so are we.
    let mut s = Seconds::new();
    for _ in 0..5 {
        s.now.at_ms += 5 * SECOND;
        s.next(1_000, 2, 900_000, 100);
    }
    assert_eq!(s.gauge.danger(), Some(Danger::Red));
}

#[test]
fn yellow_begins_with_256_mb_of_swap_in_20_seconds() {
    assert_eq!(Seconds::new().next(20_000, 1, 0, 255), Danger::None);
    assert_eq!(Seconds::new().next(20_000, 1, 0, 256), Danger::Yellow);
    // The reading before the first MB is 20 seconds old in the end, or 21.
    for (seconds, danger) in [(18, Danger::Yellow), (19, Danger::None)] {
        let mut s = Seconds::new();
        s.next(20_000, 1, 0, 1);
        for _ in 0..seconds {
            s.next(20_000, 1, 0, 0);
        }
        assert_eq!(s.next(20_000, 1, 0, 255), danger, "{seconds}");
    }
}

#[test]
fn red_needs_little_memory_and_one_more_sign() {
    for (available_mb, pressure, pages, swap_mb, red) in [
        (6_999, 1, 0, 0, false),
        (6_999, 2, 0, 0, true),
        (7_000, 2, 0, 0, false),
        (6_999, 1, 50_000, 0, false),
        (6_999, 1, 50_001, 0, true),
        (7_000, 1, 50_001, 0, false),
        (7_000, 2, 50_001, 0, true),
        (7_000, 2, 50_000, 0, false),
        (7_000, 1, 0, 1_024, false),
        (6_999, 1, 0, 1_024, true),
    ] {
        let danger = Seconds::new().five(available_mb, pressure, pages, swap_mb);
        let what = format!("{available_mb} {pressure} {pages} {swap_mb}");
        assert_eq!(danger == Danger::Red, red, "{what}");
        assert!(danger <= Danger::Red);
    }
}

#[test]
fn red_begins_with_1_gb_of_swap() {
    for (swap_mb, danger) in [(1_023, Danger::Yellow), (1_024, Danger::Red)] {
        let mut s = Seconds::new();
        s.next(6_999, 1, 0, swap_mb);
        for _ in 0..3 {
            s.next(6_999, 1, 0, 0);
        }
        assert_eq!(s.next(6_999, 1, 0, 0), danger, "{swap_mb}");
    }
}

#[test]
fn red_is_five_of_six() {
    let mut s = Seconds::new();
    let mut seen = Vec::new();
    for bad in [1, 1, 0, 1, 1, 0, 1, 1, 1, 1, 0, 0] {
        seen.push(s.next(6_999, 1 + bad, 0, 0) == Danger::Red);
    }
    let red = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0].map(|r| r == 1);
    assert_eq!(seen, red);
}

#[test]
fn critical_is_what_macos_calls_critical() {
    assert_eq!(Seconds::new().next(40_000, 4, 0, 0), Danger::Critical);
    assert!(Seconds::new().next(40_000, 2, 0, 0) < Danger::Critical);
}

#[test]
fn calm_lasts_from_the_first_harmless_reading() {
    let mut s = Seconds::new();
    s.next(6_999, 1, 0, 0);
    let mut calm = Vec::new();
    for second in 1..=302 {
        s.next(20_000, 1, 0, 0);
        let quiet_ms = s.gauge.quiet_ms(s.now.at_ms);
        if quiet_ms == s.rules.calm_ms || quiet_ms == s.rules.calm_second_ms {
            calm.push(second);
        }
    }
    assert_eq!(calm, [31, 301], "30 seconds after the first, and 5 minutes");
}

#[test]
fn nobody_knows_anything_without_a_reading() {
    let mut s = Seconds::new();
    s.five(6_999, 2, 0, 0);
    s.gauge.read(None, &s.rules);
    assert_eq!(s.gauge.danger(), None);
    assert!(!s.gauge.may_start());
    let one = [candidate(1, 1_000, 1_000)];
    let act = Stopper::default().next(s.now.at_ms, &mut s.gauge, &[], &one, &s.rules);
    assert_eq!(act, Act::Nothing);
}

fn candidate(id: JobId, asked_mb: u64, used_mb: u64) -> Candidate {
    Candidate {
        id,
        level: Level::Normal,
        asked_mb,
        used_mb,
        memory_stops: 0,
        started_ms: id as u64,
    }
}

#[test]
fn a_quarter_more_than_asked_for_is_too_much() {
    let rules = rules();
    let honest = candidate(2, 1_000, 1_000);
    for (used_mb, first) in [(1_249, 2), (1_251, 1)] {
        let all = [candidate(1, 1_000, used_mb), honest.clone()];
        assert_eq!(pick(&all, &rules), Some(first), "{used_mb}");
    }
}

#[test]
fn exactly_a_quarter_more_is_too_much() {
    let all = [candidate(1, 1_000, 1_250), candidate(2, 1_000, 1_000)];
    assert_eq!(pick(&all, &rules()), Some(1));
}

/// A machine that stays bad after job 1 was asked to stop. When does the next
/// one have to go?
fn next_stop_after(pressure: u64, gone_after: Option<u64>) -> (u64, Act) {
    let mut s = Seconds::new();
    let mut stopper = Stopper::default();
    let first = [candidate(1, 1_000, 1_000)];
    let act = loop {
        s.next(5_000, pressure, 0, 0);
        let act = stopper.next(s.now.at_ms, &mut s.gauge, &[], &first, &s.rules);
        if act != Act::Nothing {
            break act;
        }
    };
    let grace_secs = if pressure == 4 { 3 } else { 10 };
    assert_eq!(act, Act::Stop { id: 1, grace_secs });
    let second = [candidate(2, 1_000, 1_000)];
    for seconds in 1.. {
        s.next(5_000, pressure, 0, 0);
        let first = Stopping {
            id: 1,
            for_ms: seconds * SECOND,
            grace_secs: Some(grace_secs),
        };
        let is_there = gone_after.is_none_or(|gone| seconds < gone);
        let under_way: &[Stopping] = if is_there { &[first] } else { &[] };
        let act = stopper.next(s.now.at_ms, &mut s.gauge, under_way, &second, &s.rules);
        if act != Act::Nothing {
            return (seconds, act);
        }
    }
    unreachable!("the loop has no other end")
}

#[test]
fn the_next_stop_comes_when_the_first_has_shown_what_it_brings() {
    let stop = |grace_secs| Act::Stop { id: 2, grace_secs };
    // Gone after 4 seconds, 10 to settle, and then five readings.
    assert_eq!(next_stop_after(2, Some(4)), (4 + 10 + 4, stop(10)));
    // Not gone for a minute, and then five new readings.
    assert_eq!(next_stop_after(2, None), (60 + 5, stop(10)));
    assert_eq!(next_stop_after(4, Some(2)), (2, stop(3)), "at once");
    assert_eq!(next_stop_after(4, None), (10, stop(3)));
}

#[test]
fn a_stop_that_is_under_way_is_hurried_once_when_it_gets_critical() {
    let mut s = Seconds::new();
    let mut stopper = Stopper::default();
    let mut under_way = [Stopping {
        id: 1,
        for_ms: 5 * SECOND,
        grace_secs: Some(10),
    }];
    s.next(5_000, 4, 0, 0);
    let others = [candidate(2, 1_000, 1_000)];
    let now = s.now.at_ms;
    let act = stopper.next(now, &mut s.gauge, &under_way, &others, &s.rules);
    let hurry = Act::Hurry {
        id: 1,
        grace_secs: 3,
    };
    assert_eq!(act, hurry);
    under_way[0].grace_secs = Some(3);
    let act = stopper.next(now, &mut s.gauge, &under_way, &others, &s.rules);
    assert_eq!(act, Act::Nothing);
}

#[test]
fn memory_needs_a_moment_even_if_another_stop_is_under_way() {
    let mut s = Seconds::new();
    let mut stopper = Stopper::default();
    let third = [candidate(3, 1_000, 1_000)];
    // Job 1 does not stop. Job 2 had to go after 10 seconds, when things were
    // critical, and is gone one second before we give up on job 1.
    let mut third_stops = None;
    for second in 50..=80 {
        s.next(5_000, 2, 0, 0);
        let stopping = |id, asked: u64| Stopping {
            id,
            for_ms: (second - asked) * SECOND,
            grace_secs: Some(3),
        };
        let under_way = [stopping(1, 0), stopping(2, 10)];
        let there = if second < 59 { 2 } else { 1 };
        let now = s.now.at_ms;
        let act = stopper.next(now, &mut s.gauge, &under_way[..there], &third, &s.rules);
        if act != Act::Nothing {
            third_stops = third_stops.or(Some(second));
        }
    }
    assert_eq!(third_stops, Some(59 + 10 + 4));
}

const NOW: i64 = 1_800_000_000;

fn slots(book: &Book, now: i64) -> Allowed {
    book.allowed(now, &rules())
}

/// The scheduler has started here once before.
fn used_book() -> Book {
    let mut book = Book::default();
    book.on_start(0, "25A9", NOW, &rules());
    assert_eq!(slots(&book, NOW), Allowed::Slots(4));
    book
}

#[test]
fn one_at_a_time_for_24_hours_after_a_crash_and_then_one_less() {
    let day_after = NOW + DAY_SECS;
    for (lost, most) in [(9, 4), (4, 3), (3, 2), (2, 1), (1, 4)] {
        let mut book = used_book();
        book.on_start(lost, "25A9", NOW, &rules());
        let one = Allowed::OneForNow { until: day_after };
        assert_eq!(slots(&book, day_after - 1), one);
        assert_eq!(slots(&book, day_after), Allowed::Slots(most), "{lost}");
        // It never gets more again, whatever happens later.
        book.on_start(4, "25A9", day_after, &rules());
        let later = day_after + DAY_SECS;
        assert_eq!(slots(&book, later), Allowed::Slots(most.min(3)), "{lost}");
    }
}

#[test]
fn two_crashes_within_24_hours_keep_gpu_jobs_out_until_somebody_says_go() {
    for (apart, held) in [(DAY_SECS - 1, true), (DAY_SECS + 1, false)] {
        let mut book = used_book();
        book.on_start(1, "25A9", NOW, &rules());
        book.on_start(1, "25A9", NOW + apart, &rules());
        assert_eq!(slots(&book, NOW + apart) == Allowed::Held, held, "{apart}");
        let much_later = NOW + 9 * DAY_SECS;
        assert_eq!(slots(&book, much_later) == Allowed::Held, held);
        assert_eq!(book.resume(false), held);
        let until = NOW + apart + DAY_SECS;
        assert_eq!(slots(&book, until - 1), Allowed::OneForNow { until });
        assert_eq!(slots(&book, until), Allowed::Slots(4));
    }
}

#[test]
fn a_fixed_number_goes_by_no_history_except_a_crash_today() {
    let fixed = Rules {
        gpu_slots: Some(3),
        ..rules()
    };
    let mut book = used_book();
    book.on_start(2, "25A9", NOW, &rules());
    let day_after = NOW + DAY_SECS;
    let one = Allowed::OneForNow { until: day_after };
    assert_eq!(book.allowed(day_after - 1, &fixed), one);
    assert_eq!(book.allowed(day_after, &fixed), Allowed::Slots(3));
    assert_eq!(slots(&book, day_after), Allowed::Slots(1), "not forgotten");
    book.on_start(1, "25A9", day_after, &rules());
    book.on_start(1, "25A9", day_after + 1, &rules());
    assert_eq!(book.allowed(day_after + 9, &fixed), Allowed::Held);
}

#[test]
fn a_new_macos_forgets_how_many_were_too_many_but_not_the_day() {
    let mut book = used_book();
    book.on_start(2, "25A9", NOW, &rules());
    book.on_start(0, "26C1", NOW + 1, &rules());
    let day_after = NOW + DAY_SECS;
    let one = Allowed::OneForNow { until: day_after };
    assert_eq!(slots(&book, day_after - 1), one);
    assert_eq!(slots(&book, day_after), Allowed::Slots(4));
}

#[test]
fn a_new_macos_forgets_the_crash_before_it() {
    let mut book = used_book();
    book.on_start(2, "26C1", NOW, &rules());
    assert_eq!(slots(&book, NOW + DAY_SECS), Allowed::Slots(4));
}

#[test]
fn a_clock_that_was_set_back_makes_the_day_start_over() {
    let mut book = used_book();
    book.on_start(1, "25A9", NOW, &rules());
    let earlier = NOW - 5 * DAY_SECS;
    book.mind_the_clock(earlier);
    let until = earlier + DAY_SECS;
    assert_eq!(slots(&book, until - 1), Allowed::OneForNow { until });
    assert_eq!(slots(&book, until), Allowed::Slots(4));
}

/// GPU jobs ran for an hour. Before them 5 GB were locked, now so much more.
fn after_a_batch(more_mb: u64) -> Book {
    let mut book = used_book();
    book.watch_wired(true, 5_000, "boot", HOUR, &rules());
    book.watch_wired(true, 30_000, "boot", 2 * HOUR - SECOND, &rules());
    book.watch_wired(false, 5_000 + more_mb, "boot", 2 * HOUR, &rules());
    book
}

#[test]
fn memory_that_is_missing_after_ten_minutes_is_an_alarm() {
    let mut book = after_a_batch(4_097);
    book.watch_wired(false, 9_097, "boot", 2 * HOUR + 10 * MINUTE - 1, &rules());
    assert!(!book.leaked());
    book.watch_wired(false, 9_097, "boot", 2 * HOUR + 10 * MINUTE, &rules());
    assert!(book.leaked());
    assert_eq!(slots(&book, NOW), Allowed::Slots(4), "but nobody stays out");
    book.watch_wired(false, 9_000, "boot", 3 * HOUR, &rules());
    assert!(!book.leaked());
}

#[test]
fn less_than_4_gb_more_is_no_alarm() {
    let mut book = after_a_batch(4_095);
    book.watch_wired(false, 9_095, "boot", 3 * HOUR, &rules());
    assert!(!book.leaked());
}

#[test]
fn exactly_4_gb_more_is_an_alarm() {
    let mut book = after_a_batch(4_096);
    book.watch_wired(false, 9_096, "boot", 3 * HOUR, &rules());
    assert!(book.leaked());
}

#[test]
fn jobs_that_start_before_the_memory_is_back_belong_to_the_same_batch() {
    let mut book = after_a_batch(8_000);
    book.watch_wired(true, 13_000, "boot", 2 * HOUR + MINUTE, &rules());
    assert_eq!(book.wired_before_mb(), Some(5_000));
    book.watch_wired(false, 13_000, "boot", 3 * HOUR, &rules());
    book.watch_wired(false, 13_000, "boot", 3 * HOUR + 10 * MINUTE, &rules());
    assert!(book.leaked());
    // After a restart the old number says nothing.
    book.watch_wired(false, 13_000, "next boot", MINUTE, &rules());
    assert!(!book.leaked());
}
