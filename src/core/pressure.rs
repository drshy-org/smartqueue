//! How short of memory the machine is, judged from one reading per second.
//!
//! What is left does not say enough. macOS compresses memory and writes it to
//! disk, so the free part stops falling long before the machine does. So the
//! dangerous levels need a second sign: pressure as macOS reports it, pages
//! that have to be brought back, or growing swap.

use std::collections::VecDeque;

use super::rules::Rules;
use super::units::size;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Danger {
    None,
    /// Start nothing new.
    Yellow,
    /// Stop a job, if this lasts.
    Red,
    /// Stop a job at once.
    Critical,
}

impl Danger {
    pub fn as_str(self) -> &'static str {
        match self {
            Danger::None => "none",
            Danger::Yellow => "yellow",
            Danger::Red => "red",
            Danger::Critical => "critical",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reading {
    pub at_ms: u64,
    pub available_mb: u64,
    /// 1 normal, 2 warning, 4 critical.
    pub pressure: u64,
    /// Pages decompressed or read back from swap since the machine started.
    pub pages_back: u64,
    pub swap_mb: u64,
}

const SWAP_WINDOW_MS: u64 = 20_000;
/// Red means this many of the last `LOOKS` readings.
const ENOUGH: usize = 5;
const LOOKS: usize = 6;
/// So many fast readings in a row are yellow.
const FAST_LOOKS: u32 = 3;
/// After a gap, for example because the machine has slept, the readings from
/// before say nothing about now. Not less: a machine that is short of memory is
/// slow, and so are we.
const GAP_MS: u64 = 30_000;

#[derive(Clone, Debug, Default)]
pub struct Gauge {
    readings: VecDeque<Reading>,
    /// Whether each of the last readings was a red one.
    tight: VecDeque<bool>,
    fast: u32,
    /// Readings before this do not count towards red: a job has just been
    /// stopped, and its memory is still coming back.
    count_from_ms: u64,
    danger: Option<Danger>,
    why: String,
    /// The numbers of the last red reading.
    numbers: String,
    /// Since when every reading has been harmless.
    quiet_since_ms: Option<u64>,
    /// For how long all in all, since memory last ran out.
    calm_ms: u64,
}

impl Gauge {
    /// `None` if the numbers could not be read. That is not the same as zero:
    /// then nothing is known, so nothing is started and nothing is stopped.
    pub fn read(&mut self, reading: Option<Reading>, rules: &Rules) {
        let Some(now) = reading else {
            self.forget();
            self.danger = None;
            (self.quiet_since_ms, self.calm_ms) = (None, 0);
            self.why = "the memory of the machine cannot be read".into();
            return;
        };
        let before = self.readings.back().copied();
        if before.is_some_and(|b| now.at_ms <= b.at_ms) {
            return;
        }
        if before.is_some_and(|b| now.at_ms - b.at_ms > GAP_MS) {
            self.forget();
            (self.quiet_since_ms, self.calm_ms) = (None, 0);
        }
        let rate = self.readings.back().map_or(0, |b| {
            now.pages_back.saturating_sub(b.pages_back) * 1000 / (now.at_ms - b.at_ms)
        });
        self.readings.push_back(now);
        self.readings
            .retain(|r| now.at_ms - r.at_ms <= SWAP_WINDOW_MS);
        let swap = self.swap_growth(0);
        let swap_since = self.swap_growth(self.count_from_ms);

        let warned = now.pressure >= 2;
        let racing = rate > rules.page_rate_red;
        let low = now.available_mb < rules.danger_line_mb;
        let tight =
            low && (warned || racing || swap_since >= rules.swap_growth_mb) || warned && racing;
        if now.at_ms >= self.count_from_ms {
            self.tight.push_back(tight);
            if self.tight.len() > LOOKS {
                self.tight.pop_front();
            }
        }
        self.fast = if rate > rules.page_rate_yellow {
            self.fast + 1
        } else {
            0
        };

        if tight {
            self.numbers = format!(
                "{} available, pressure level {}, {rate} pages a second brought back, swap grew by {}",
                size(now.available_mb),
                now.pressure,
                size(swap_since)
            );
        }

        let red = self.tight.iter().filter(|&&t| t).count() >= ENOUGH;
        let (danger, why) = if now.pressure >= 4 {
            (
                Danger::Critical,
                "macOS reports critical memory pressure".to_owned(),
            )
        } else if red {
            // It may just be over, and the numbers of now would not explain it.
            let when = if tight {
                "is running out"
            } else {
                "was running out a moment ago"
            };
            (Danger::Red, format!("memory {when}: {}", self.numbers))
        } else if now.available_mb < rules.reserve_mb {
            (
                Danger::Yellow,
                format!(
                    "only {} are available, less than the reserve of {}",
                    size(now.available_mb),
                    size(rules.reserve_mb)
                ),
            )
        } else if warned && self.fast >= FAST_LOOKS {
            (
                Danger::Yellow,
                format!("macOS is busy bringing memory back, {rate} pages a second"),
            )
        } else if swap >= rules.swap_growth_yellow_mb() {
            (
                Danger::Yellow,
                format!("swap has grown by {} in 20 seconds", size(swap)),
            )
        } else {
            (Danger::None, String::new())
        };
        if danger >= Danger::Red {
            self.calm_ms = 0;
        }
        if danger == Danger::None {
            if let (Some(_), Some(before)) = (self.quiet_since_ms, before) {
                self.calm_ms += now.at_ms - before.at_ms;
            }
            self.quiet_since_ms.get_or_insert(now.at_ms);
        } else {
            self.quiet_since_ms = None;
        }
        self.danger = Some(danger);
        self.why = why;
    }

    fn swap_growth(&self, from_ms: u64) -> u64 {
        let used = || {
            let counted = self.readings.iter().filter(move |r| r.at_ms >= from_ms);
            counted.map(|r| r.swap_mb)
        };
        let lowest = used().min().unwrap_or(0);
        used().next_back().unwrap_or(0).saturating_sub(lowest)
    }

    fn forget(&mut self) {
        self.readings.clear();
        self.tight.clear();
        self.fast = 0;
    }

    /// Start counting towards red from scratch, with readings from then on.
    /// Otherwise what made us stop one job would make us stop another.
    pub fn count_from(&mut self, at_ms: u64) {
        self.tight.clear();
        self.count_from_ms = at_ms;
        if self.danger == Some(Danger::Red) {
            self.danger = Some(Danger::Yellow);
        }
    }

    /// `None`: nothing is known.
    pub fn danger(&self) -> Option<Danger> {
        self.danger
    }

    pub fn why(&self) -> &str {
        &self.why
    }

    pub fn last(&self) -> Option<&Reading> {
        self.readings.back()
    }

    /// For how long nothing has been wrong.
    pub fn quiet_ms(&self, now_ms: u64) -> u64 {
        self.quiet_since_ms
            .map_or(0, |since| now_ms.saturating_sub(since))
    }

    /// The same all in all, since memory last ran out. Being a little short for
    /// a moment does not count, but does not start it over either. A busy
    /// machine may never be quiet for long.
    pub fn calm_ms(&self, now_ms: u64) -> u64 {
        let last = self.last().filter(|_| self.quiet_since_ms.is_some());
        self.calm_ms + last.map_or(0, |r| now_ms.saturating_sub(r.at_ms))
    }

    /// One reading is enough to start a job on a relaxed machine. If macOS
    /// already warns, look long enough to see how much it has to bring back.
    pub fn may_start(&self) -> bool {
        self.danger == Some(Danger::None)
            && (self.last().is_some_and(|r| r.pressure < 2)
                || self.readings.len() > FAST_LOOKS as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Total 64 GB: reserve and danger line are 9830 MB.
    fn rules() -> Rules {
        Rules::for_machine(65_536, 1_000_000)
    }

    struct Tape {
        gauge: Gauge,
        now: Reading,
    }

    impl Tape {
        fn new() -> Self {
            let now = Reading {
                at_ms: 100_000,
                available_mb: 30_000,
                pressure: 1,
                pages_back: 5_000_000,
                swap_mb: 20_000,
            };
            Tape {
                gauge: Gauge::default(),
                now,
            }
        }

        /// One second later: available, pressure, pages a second, swap growth.
        fn second(&mut self, available: u64, pressure: u64, rate: u64, swap: i64) -> Danger {
            self.now.at_ms += 1_000;
            self.now.available_mb = available;
            self.now.pressure = pressure;
            self.now.pages_back += rate;
            self.now.swap_mb = self.now.swap_mb.checked_add_signed(swap).unwrap();
            self.gauge.read(Some(self.now), &rules());
            self.gauge.danger().unwrap()
        }

        fn seconds(&mut self, n: u32, available: u64, pressure: u64, rate: u64) -> Danger {
            let mut last = Danger::None;
            for _ in 0..n {
                last = self.second(available, pressure, rate, 0);
            }
            last
        }
    }

    #[test]
    fn little_memory_alone_is_only_yellow() {
        let mut t = Tape::new();
        assert_eq!(
            t.second(9_830, 1, 0, 0),
            Danger::None,
            "exactly the reserve"
        );
        assert_eq!(t.seconds(100, 1_000, 1, 0), Danger::Yellow);
        assert_eq!(t.second(9_830, 1, 0, 0), Danger::None);
        // Much swap that does not grow is how some machines always are.
        t.now.swap_mb = 30_000;
        assert_eq!(t.seconds(21, 30_000, 1, 0), Danger::None);
    }

    #[test]
    fn red_takes_five_of_six_readings() {
        for (pressure, rate) in [(2, 0), (1, 50_001), (2, 50_001)] {
            let mut t = Tape::new();
            t.second(30_000, 1, 0, 0);
            assert_eq!(t.seconds(4, 9_000, pressure, rate), Danger::Yellow);
            assert_eq!(t.second(9_000, 1, 0, 0), Danger::Yellow, "one good reading");
            assert_eq!(t.second(9_000, pressure, rate, 0), Danger::Red);
            assert_eq!(t.second(9_000, 1, 0, 0), Danger::Yellow, "two of six");
        }
    }

    #[test]
    fn the_numbers_are_those_that_were_red() {
        let mut t = Tape::new();
        t.second(30_000, 1, 0, 0);
        assert_eq!(t.seconds(6, 5_120, 2, 7), Danger::Red);
        let numbers =
            "5.0 GB available, pressure level 2, 7 pages a second brought back, swap grew by 0 MB";
        assert_eq!(t.gauge.why(), format!("memory is running out: {numbers}"));
        // Somebody has just given back a lot, and that is not why.
        assert_eq!(t.second(40_000, 1, 0, 0), Danger::Red);
        let over = format!("memory was running out a moment ago: {numbers}");
        assert_eq!(t.gauge.why(), over);
        assert_eq!(t.second(40_000, 1, 0, 0), Danger::None);
        assert_eq!(t.gauge.why(), "");
    }

    #[test]
    fn swap_counts_only_if_memory_is_low_as_well() {
        let mut t = Tape::new();
        t.second(30_000, 1, 0, 0);
        assert_eq!(t.second(30_000, 1, 0, 255), Danger::None);
        assert_eq!(t.second(30_000, 1, 0, 1), Danger::Yellow);
        assert_eq!(t.second(30_000, 1, 0, 5_000), Danger::Yellow);
        assert_eq!(t.seconds(10, 9_000, 1, 0), Danger::Red);
        // Twenty seconds later it is old news.
        assert_eq!(t.seconds(20, 9_000, 1, 0), Danger::Yellow);
        assert_eq!(t.second(30_000, 1, 0, 0), Danger::None);
    }

    #[test]
    fn a_warning_and_many_pages_are_red_however_much_is_left() {
        let mut t = Tape::new();
        t.second(30_000, 1, 0, 0);
        assert_eq!(t.seconds(2, 30_000, 2, 10_001), Danger::None);
        assert_eq!(t.second(30_000, 2, 10_001, 0), Danger::Yellow);
        assert_eq!(t.second(30_000, 2, 10_000, 0), Danger::None);
        assert_eq!(t.seconds(5, 30_000, 2, 50_001), Danger::Red);
        assert_eq!(t.seconds(9, 30_000, 1, 90_000), Danger::None);
    }

    #[test]
    fn critical_pressure_needs_only_one_reading() {
        let mut t = Tape::new();
        assert_eq!(t.second(30_000, 4, 0, 0), Danger::Critical);
        assert_eq!(t.second(30_000, 1, 0, 0), Danger::None);
    }

    #[test]
    fn after_a_gap_everything_starts_afresh() {
        let mut t = Tape::new();
        assert_eq!(t.seconds(5, 9_000, 2, 0), Danger::Red);
        // Asleep for an hour. The counters went on, slowly.
        t.now.at_ms += 3_600_000;
        t.now.pages_back += 50_000_000;
        t.now.swap_mb += 9_000;
        assert_eq!(t.second(30_000, 1, 0, 0), Danger::None);
        assert_eq!(t.gauge.quiet_ms(t.now.at_ms), 0);
        assert_eq!(t.seconds(4, 9_000, 2, 0), Danger::Yellow);
    }

    #[test]
    fn not_knowing_is_not_the_same_as_having_none() {
        let mut t = Tape::new();
        assert!(!t.gauge.may_start(), "nothing has been read yet");
        t.seconds(5, 9_000, 2, 0);
        t.gauge.read(None, &rules());
        assert_eq!(t.gauge.danger(), None);
        assert!(!t.gauge.may_start() && !t.gauge.why().is_empty());
        assert_eq!(t.second(30_000, 1, 0, 0), Danger::None);
        assert!(t.gauge.may_start());
    }

    #[test]
    fn what_made_us_stop_one_job_does_not_stop_another() {
        let mut t = Tape::new();
        t.second(9_000, 1, 0, 0);
        t.second(9_000, 1, 0, 3_000);
        assert_eq!(t.seconds(4, 9_000, 1, 0), Danger::Red);
        t.gauge.count_from(t.now.at_ms + 10_000);
        // The growth from before is still inside the twenty seconds.
        assert_eq!(t.seconds(16, 9_000, 1, 0), Danger::Yellow);
        // But if it goes on, it counts again.
        t.second(9_000, 1, 0, 1_500);
        assert_eq!(t.seconds(3, 9_000, 1, 0), Danger::Yellow);
        assert_eq!(t.second(9_000, 1, 0, 0), Danger::Red);
    }

    #[test]
    fn quiet_time_starts_over_with_every_bad_reading() {
        let mut t = Tape::new();
        t.seconds(31, 30_000, 1, 0);
        assert_eq!(t.gauge.quiet_ms(t.now.at_ms), 30_000);
        t.second(9_000, 1, 0, 0);
        assert_eq!(t.gauge.quiet_ms(t.now.at_ms), 0);
        t.seconds(3, 30_000, 1, 0);
        assert_eq!(t.gauge.quiet_ms(t.now.at_ms), 2_000);
    }

    #[test]
    fn a_little_short_for_a_moment_does_not_start_calm_over() {
        let mut t = Tape::new();
        t.seconds(31, 30_000, 1, 0);
        assert_eq!(t.gauge.calm_ms(t.now.at_ms + 500), 30_500);
        assert_eq!(t.seconds(9, 9_000, 1, 0), Danger::Yellow);
        assert_eq!(t.gauge.calm_ms(t.now.at_ms + 500), 30_000);
        t.seconds(3, 30_000, 1, 0);
        assert_eq!(t.gauge.calm_ms(t.now.at_ms), 32_000);
        // But running out of memory does.
        assert_eq!(t.seconds(5, 9_000, 2, 0), Danger::Red);
        t.seconds(3, 30_000, 1, 0);
        let calm_ms = t.gauge.calm_ms(t.now.at_ms);
        assert!(calm_ms <= 2_000);
        // That somebody has gone, for whatever reason, does not.
        t.gauge.count_from(t.now.at_ms);
        assert_eq!(t.gauge.calm_ms(t.now.at_ms), calm_ms);
    }

    #[test]
    fn if_macos_warns_already_the_first_reading_is_not_enough() {
        let mut t = Tape::new();
        t.second(30_000, 2, 0, 0);
        assert!(!t.gauge.may_start());
        t.seconds(3, 30_000, 2, 9_000);
        assert!(t.gauge.may_start());
    }
}
