//! How many jobs may use the GPU at the same time.
//!
//! The graphics driver of some Macs restarts the whole machine now and then,
//! more often when its memory is nearly full and several programs compute at
//! once. So there is a limit, however small the shares are, and it goes down
//! if the machine restarts unexpectedly.

use serde::{Deserialize, Serialize};

use super::rules::Rules;

pub const MOST: u32 = 4;
const DAY_SECS: i64 = 86_400;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Book {
    /// Never more than this: one less than what the machine did not survive.
    ceiling: u32,
    /// Unexpected restarts while GPU jobs were running, by the calendar. Only
    /// the last day counts, and only what came after somebody said "go on".
    crashes: Vec<i64>,
    last_crash: Option<i64>,
    /// Too many of them. Somebody has to say "go on".
    held: bool,
    os_build: String,
    batch: Option<Batch>,
    /// Earlier versions began with two and allowed more after some hours. They
    /// still find here what they need, should one of them be put back.
    #[serde(default = "first_slots")]
    slots: u32,
    #[serde(default)]
    gathered_ms: u64,
}

fn first_slots() -> u32 {
    2
}

/// GPU jobs that ran without a pause between them, and what the machine had
/// locked in memory before the first one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Batch {
    boot_id: String,
    wired_before_mb: u64,
    /// Since when none of them is there any more, by the clock of that boot.
    over_since_ms: Option<u64>,
    leaked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Allowed {
    /// None, until somebody runs `gpu-resume`.
    Held,
    /// One, because of a crash less than a day ago.
    OneForNow {
        until: i64,
    },
    Slots(u32),
}

impl Default for Book {
    fn default() -> Self {
        Book {
            ceiling: MOST,
            crashes: Vec::new(),
            last_crash: None,
            held: false,
            os_build: String::new(),
            batch: None,
            slots: first_slots(),
            gathered_ms: 0,
        }
    }
}

impl Book {
    pub fn allowed(&self, now: i64, rules: &Rules) -> Allowed {
        if self.held {
            return Allowed::Held;
        }
        match self.last_crash {
            Some(at) if now < at + DAY_SECS => Allowed::OneForNow {
                until: at + DAY_SECS,
            },
            _ => Allowed::Slots(rules.gpu_slots.unwrap_or(self.ceiling.min(MOST))),
        }
    }

    /// The machine has not survived more than this.
    pub fn has_learned(&self) -> bool {
        self.ceiling < MOST
    }

    /// Call this once when the scheduler starts. `lost`: so many jobs were on
    /// the GPU when the machine restarted unexpectedly, whether they were
    /// starting, running, stopping, or only something of them was left.
    pub fn on_start(&mut self, lost: u32, os_build: &str, now: i64, rules: &Rules) {
        self.mind_the_clock(now);
        if lost > 0 {
            if lost > 1 {
                self.lower(self.ceiling.min(lost - 1));
            }
            self.crashes.retain(|at| now < at + DAY_SECS);
            self.crashes.push(now);
            self.last_crash = Some(now);
            if self.crashes.len() >= rules.gpu_crash_hold as usize {
                self.held = true;
            }
        }
        // Another version of macOS may have a better driver, or a worse one.
        if self.os_build != os_build {
            if !self.os_build.is_empty() {
                self.lower(MOST);
            }
            os_build.clone_into(&mut self.os_build);
        }
    }

    fn lower(&mut self, ceiling: u32) {
        self.ceiling = ceiling;
        self.slots = first_slots().min(ceiling);
        self.gathered_ms = 0;
    }

    /// A time in the future means that the calendar has been set back. Then
    /// the day starts over.
    pub fn mind_the_clock(&mut self, now: i64) {
        for at in self.crashes.iter_mut().chain(&mut self.last_crash) {
            *at = (*at).min(now);
        }
    }

    /// Somebody says "go on". `forget`: it was no crash, for example only the
    /// power. Returns whether that has changed anything.
    pub fn resume(&mut self, forget: bool) -> bool {
        let before = self.clone();
        if forget {
            *self = Book {
                os_build: std::mem::take(&mut self.os_build),
                batch: self.batch.take(),
                ..Book::default()
            };
        } else if self.held {
            self.held = false;
            self.crashes.clear();
        }
        *self != before
    }

    /// Watch whether the memory comes back after the last GPU job. `present`:
    /// GPU jobs are there, or something that they have left behind. The first
    /// call for them has to come before the first one starts.
    pub fn watch_wired(
        &mut self,
        present: bool,
        wired_mb: u64,
        boot_id: &str,
        now_ms: u64,
        rules: &Rules,
    ) {
        if self.batch.as_ref().is_some_and(|b| b.boot_id != boot_id) {
            self.batch = None;
        }
        if present {
            // If the last batch has not given everything back yet, this is a
            // part of it. Otherwise what is missing would become normal.
            let batch = self.batch.get_or_insert_with(|| Batch {
                boot_id: boot_id.to_owned(),
                wired_before_mb: wired_mb,
                over_since_ms: None,
                leaked: false,
            });
            batch.over_since_ms = None;
            return;
        }
        let Some(batch) = &mut self.batch else {
            return;
        };
        let since = *batch.over_since_ms.get_or_insert(now_ms);
        if now_ms.saturating_sub(since) < rules.gpu_leak_after_ms {
            return;
        }
        if wired_mb < batch.wired_before_mb + rules.gpu_leak_mb {
            self.batch = None;
        } else {
            batch.leaked = true;
        }
    }

    /// The last GPU jobs have been over for a while, and still memory is
    /// missing.
    pub fn leaked(&self) -> bool {
        self.batch.as_ref().is_some_and(|b| b.leaked)
    }

    /// Whether readings are still needed although no job is there.
    pub fn is_watching(&self) -> bool {
        self.batch.is_some()
    }

    pub fn wired_before_mb(&self) -> Option<u64> {
        self.batch.as_ref().map(|b| b.wired_before_mb)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600;
    const T: i64 = 1_800_000_000;

    fn rules() -> Rules {
        Rules::for_machine(65_536, 1_000_000)
    }

    fn started() -> Book {
        let mut book = Book::default();
        book.on_start(0, "A", T, &rules());
        book
    }

    #[test]
    fn four_at_a_time_from_the_beginning() {
        assert_eq!(started().allowed(T, &rules()), Allowed::Slots(4));
        assert!(!started().has_learned());
    }

    #[test]
    fn a_crash_means_one_at_a_time_for_a_day_and_fewer_after_that() {
        // How many were there, and how many are allowed a day later.
        for (lost, later) in [(9, 4), (5, 4), (4, 3), (3, 2), (2, 1), (1, 4)] {
            let (mut book, r) = (started(), rules());
            book.on_start(lost, "A", T, &r);
            let until = T + DAY_SECS;
            assert_eq!(book.allowed(T, &r), Allowed::OneForNow { until });
            assert_eq!(book.allowed(until - 1, &r), Allowed::OneForNow { until });
            assert_eq!(book.allowed(until, &r), Allowed::Slots(later), "{lost}");
            assert_eq!(book.has_learned(), later < 4);
            // It never goes up again by itself.
            let weeks_later = T + 100 * DAY_SECS;
            book.on_start(0, "A", weeks_later, &r);
            assert_eq!(book.allowed(weeks_later, &r), Allowed::Slots(later));
        }
    }

    #[test]
    fn the_lowest_of_several_crashes_counts() {
        let (mut book, r) = (started(), rules());
        for (day, lost, later) in [(0, 4, 3), (2, 4, 3), (4, 1, 3), (6, 3, 2), (8, 4, 2)] {
            let at = T + day * DAY_SECS;
            book.on_start(lost, "A", at, &r);
            assert_eq!(
                book.allowed(at + DAY_SECS, &r),
                Allowed::Slots(later),
                "{day}"
            );
        }
    }

    #[test]
    fn two_crashes_in_a_day_need_somebody_to_say_go_on() {
        let (mut book, r) = (started(), rules());
        book.on_start(1, "A", T, &r);
        book.on_start(0, "A", T + HOUR, &r);
        assert!(!book.resume(false), "nothing is held");
        book.on_start(1, "A", T + 24 * HOUR, &r);
        assert!(!matches!(book.allowed(T + 24 * HOUR, &r), Allowed::Held));
        book.on_start(3, "A", T + 30 * HOUR, &r);
        assert_eq!(book.allowed(T + 900 * HOUR, &r), Allowed::Held);
        assert!(book.resume(false));
        // One at a time until a day after the last one, and no more than two.
        let until = T + 54 * HOUR;
        assert_eq!(
            book.allowed(T + 31 * HOUR, &r),
            Allowed::OneForNow { until }
        );
        assert_eq!(book.allowed(until, &r), Allowed::Slots(2));
        // It counts from zero again.
        book.on_start(1, "A", T + 32 * HOUR, &r);
        assert!(!matches!(book.allowed(T + 32 * HOUR, &r), Allowed::Held));
    }

    #[test]
    fn it_was_only_the_power() {
        let (mut book, r) = (started(), rules());
        book.on_start(2, "A", T, &r);
        book.on_start(2, "A", T, &r);
        assert_eq!(book.allowed(T, &r), Allowed::Held);
        assert!(book.resume(true));
        assert_eq!(book.allowed(T, &r), Allowed::Slots(4), "all is forgotten");
        book.on_start(2, "A", T, &r);
        assert!(!matches!(book.allowed(T, &r), Allowed::Held));
        assert!(!started().resume(true), "nothing to forget");
    }

    #[test]
    fn another_macos_gets_another_chance_but_not_at_once() {
        let (mut book, r) = (started(), rules());
        book.on_start(2, "A", T, &r);
        book.on_start(0, "B", T + HOUR, &r);
        let until = T + DAY_SECS;
        assert_eq!(book.allowed(T + HOUR, &r), Allowed::OneForNow { until });
        assert_eq!(book.allowed(until, &r), Allowed::Slots(4));
        book.on_start(1, "B", until, &r);
        book.on_start(1, "C", until, &r);
        assert_eq!(book.allowed(until, &r), Allowed::Held);
    }

    #[test]
    fn a_fixed_number_ignores_what_was_learned_but_not_the_rest() {
        let mut r = rules();
        r.gpu_slots = Some(6);
        let mut book = started();
        assert_eq!(book.allowed(T, &r), Allowed::Slots(6));
        book.on_start(3, "A", T, &r);
        assert!(matches!(book.allowed(T, &r), Allowed::OneForNow { .. }));
        let later = T + DAY_SECS;
        assert_eq!(book.allowed(later, &r), Allowed::Slots(6));
        assert_eq!(book.allowed(later, &rules()), Allowed::Slots(2));
        book.on_start(1, "A", later, &r);
        book.on_start(1, "A", later, &r);
        assert_eq!(book.allowed(later, &r), Allowed::Held);
    }

    #[test]
    fn what_earlier_versions_have_written_still_counts_and_the_other_way_round() {
        // As an earlier version has written it: it had got to three, and then crashed.
        let old = format!(
            r#"{{"slots":2,"ceiling":2,"gathered_ms":5000,"crashes":[{T}],"last_crash":{T},"held":false,"os_build":"A","batch":null}}"#
        );
        let mut book: Book = serde_json::from_str(&old).unwrap();
        let r = rules();
        book.on_start(0, "A", T + HOUR, &r);
        let until = T + DAY_SECS;
        assert_eq!(book.allowed(T + HOUR, &r), Allowed::OneForNow { until });
        assert_eq!(book.allowed(until, &r), Allowed::Slots(2));
        // It wants all of these. Without them it would believe in a crash.
        let new = serde_json::to_value(Book::default()).unwrap();
        for key in [
            "slots",
            "ceiling",
            "gathered_ms",
            "crashes",
            "last_crash",
            "held",
            "os_build",
            "batch",
        ] {
            assert!(new.get(key).is_some(), "{key}");
        }
    }

    #[test]
    fn if_the_calendar_was_set_back_the_day_starts_over() {
        let (mut book, r) = (started(), rules());
        book.on_start(1, "A", T, &r);
        let earlier = T - 100 * DAY_SECS;
        book.mind_the_clock(earlier);
        let until = earlier + DAY_SECS;
        assert_eq!(book.allowed(earlier, &r), Allowed::OneForNow { until });
    }

    #[test]
    fn memory_that_does_not_come_back_is_noticed() {
        let (mut book, r) = (started(), rules());
        let minute = 60_000;
        book.watch_wired(true, 5_000, "x", 0, &r);
        book.watch_wired(true, 30_000, "x", minute, &r);
        book.watch_wired(false, 20_000, "x", 2 * minute, &r);
        book.watch_wired(false, 9_096, "x", 11 * minute, &r);
        // The next one starts before it is certain, so it is the same batch.
        book.watch_wired(true, 9_096, "x", 11 * minute, &r);
        assert_eq!(book.wired_before_mb(), Some(5_000));
        book.watch_wired(false, 9_096, "x", 20 * minute, &r);
        assert!(!book.leaked());
        book.watch_wired(false, 9_096, "x", 30 * minute, &r);
        assert!(book.leaked());
        assert_eq!(book.allowed(T, &r), Allowed::Slots(4), "jobs may start");
        // Somewhat later it is back.
        book.watch_wired(false, 9_095, "x", 40 * minute, &r);
        assert!(!book.leaked() && !book.is_watching());
        // After a restart the old number means nothing.
        book.watch_wired(true, 5_000, "x", 50 * minute, &r);
        book.watch_wired(false, 50_000, "y", minute, &r);
        assert!(!book.is_watching());
    }
}
