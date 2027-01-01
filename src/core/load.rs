//! How busy the processor and the GPU are, for the whole machine. Only to be
//! shown: nothing here decides whether a job starts or stops.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// By two clocks that start with the machine. One of them stands still while
/// it is asleep.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Moment {
    pub awake_ns: u64,
    pub elapsed_ns: u64,
}

/// Where the numbers come from. Whatever cannot be read is `None`.
pub trait LoadReader {
    fn now(&self) -> Moment;
    /// How long the processors have been busy with the programs of users, with
    /// the system, with nothing, and with what is in no hurry. All of these
    /// begin again at 0 after a while.
    fn processors(&self) -> Option<[u32; 4]>;
    /// How long the GPU has worked, in nanoseconds, for each connection that a
    /// program has to it.
    fn gpu_times(&self) -> Option<BTreeMap<u64, u64>>;
    /// What macOS itself says in per cent: all of it, and two parts of it.
    fn gpu_percent(&self) -> Option<[u64; 3]>;
}

/// The two ways do not agree: what macOS says can be 30 points higher.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuBy {
    /// The time that the GPU has worked for each program, added up.
    Programs,
    /// The percentage that macOS shows.
    System,
}

/// What a stretch of time was like.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    /// How long it was. 0 if nothing can be said about it.
    pub ms: u64,
    pub cpu_pct: Option<f64>,
    pub gpu_pct: Option<f64>,
    pub gpu_by: Option<GpuBy>,
}

/// macOS clears its percentage when somebody reads it, and needs a while for
/// the next one. So 0 counts only if it has been 0 so many times in a row.
const ZEROS: u32 = 5;
/// The two clocks are not read at the very same time.
const ASLEEP_NS: u64 = 100_000_000;

/// Makes a [`Sample`] out of what has changed since the last time.
#[derive(Default)]
pub struct Meter {
    at: Option<Moment>,
    processors: Option<[u32; 4]>,
    gpu_times: Option<BTreeMap<u64, u64>>,
    zeros: u32,
}

impl Meter {
    /// Whatever has just been read for the first time has nothing to be
    /// compared with yet.
    pub fn next(&mut self, reader: &impl LoadReader) -> Sample {
        let now = reader.now();
        let processors = reader.processors();
        let gpu_times = reader.gpu_times();
        let awake_ns = self.at.replace(now).and_then(|before| {
            let awake = now.awake_ns.checked_sub(before.awake_ns)?;
            let all = now.elapsed_ns.checked_sub(before.elapsed_ns)?;
            // Nobody knows how much of it belongs to the time asleep.
            (awake > 0 && all.saturating_sub(awake) < ASLEEP_NS).then_some(awake)
        });
        let gpu = if gpu_times.is_some() {
            self.zeros = 0;
            let used_ns = worked_ns(self.gpu_times.as_ref(), gpu_times.as_ref());
            used_ns
                .and_then(|used| Some(used as f64 / awake_ns? as f64 * 100.0))
                .map(|pct| (pct, GpuBy::Programs))
        } else {
            let percent = reader.gpu_percent();
            let percent = percent.and_then(|all| self.believed(all));
            percent.map(|pct| (pct, GpuBy::System))
        };
        let busy = busy_percent(self.processors, processors);
        (self.processors, self.gpu_times) = (processors, gpu_times);
        let Some(awake_ns) = awake_ns else {
            return Sample::default();
        };
        Sample {
            ms: awake_ns / 1_000_000,
            cpu_pct: busy.map(tidy),
            gpu_pct: gpu.map(|(pct, _)| tidy(pct)),
            gpu_by: gpu.map(|(_, by)| by),
        }
    }

    fn believed(&mut self, percent: [u64; 3]) -> Option<f64> {
        if percent != [0; 3] {
            self.zeros = 0;
            return Some(percent[0] as f64);
        }
        self.zeros = self.zeros.saturating_add(1);
        (self.zeros >= ZEROS).then_some(0.0)
    }
}

/// How long the GPU has worked in between. The sum over all connections is of
/// no use for that: it falls when a program ends.
fn worked_ns(before: Option<&BTreeMap<u64, u64>>, now: Option<&BTreeMap<u64, u64>>) -> Option<u64> {
    let (before, now) = (before?, now?);
    let one = |(id, &ns): (&u64, &u64)| match before.get(id) {
        Some(&then) if then <= ns => ns - then,
        // It is new, or has begun anew.
        _ => ns,
    };
    Some(now.iter().map(one).fold(0, u64::saturating_add))
}

fn busy_percent(before: Option<[u32; 4]>, now: Option<[u32; 4]>) -> Option<f64> {
    let (before, now) = (before?, now?);
    let mut spent = [0; 4];
    for (i, spent) in spent.iter_mut().enumerate() {
        *spent = u64::from(now[i].wrapping_sub(before[i]));
    }
    let [user, system, idle, nice] = spent;
    let all = user + system + idle + nice;
    (all > 0).then(|| (all - idle) as f64 / all as f64 * 100.0)
}

/// Several connections may be served at the same time, so there can be more
/// than 100. More than one digit behind the point would say too much.
fn tidy(pct: f64) -> f64 {
    (pct.clamp(0.0, 100.0) * 10.0).round() / 10.0
}

/// Adds up samples.
#[derive(Clone, Copy, Debug, Default)]
struct Tally {
    ms: u64,
    pct_ms: f64,
    most_pct: f64,
}

impl Tally {
    fn add(&mut self, ms: u64, pct: Option<f64>) {
        if let Some(pct) = pct {
            self.ms += ms;
            self.pct_ms += pct * ms as f64;
            self.most_pct = self.most_pct.max(pct);
        }
    }

    fn sum_up(&self) -> Option<Busy> {
        (self.ms > 0).then(|| Busy {
            mean_pct: tidy(self.pct_ms / self.ms as f64),
            max_pct: self.most_pct,
            secs: (self.ms + 500) / 1_000,
        })
    }
}

/// How busy something was, and for how many seconds that is known.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Busy {
    pub mean_pct: f64,
    pub max_pct: f64,
    pub secs: u64,
}

/// What the machine was like during one run, with everything else that was
/// going on. Which job has used how much of it is not known.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RunLoad {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu: Option<Busy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu: Option<Busy>,
    /// Read in the other way, which cannot be compared with the first one. If
    /// both are there, the way has changed during the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_by_macos: Option<Busy>,
    /// The scheduler was started again meanwhile, and what it had read before
    /// is lost.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub incomplete: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Tallies {
    cpu: Tally,
    by_programs: Tally,
    by_system: Tally,
}

impl Tallies {
    pub fn add(&mut self, sample: &Sample) {
        self.cpu.add(sample.ms, sample.cpu_pct);
        let gpu = match sample.gpu_by {
            Some(GpuBy::Programs) => &mut self.by_programs,
            Some(GpuBy::System) => &mut self.by_system,
            None => return,
        };
        gpu.add(sample.ms, sample.gpu_pct);
    }

    /// Nothing if nothing has been read because it was so short.
    pub fn sum_up(&self, incomplete: bool) -> Option<RunLoad> {
        let load = RunLoad {
            cpu: self.cpu.sum_up(),
            gpu: self.by_programs.sum_up(),
            gpu_by_macos: self.by_system.sum_up(),
            incomplete,
        };
        let is_empty = load.cpu.is_none() && load.gpu.is_none() && load.gpu_by_macos.is_none();
        (!is_empty || incomplete).then_some(load)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: u64 = 1_000_000_000;

    /// A machine that says what it is told to say.
    #[derive(Clone, Default)]
    struct Pretended {
        at: Moment,
        ticks: Option<[u32; 4]>,
        times: Option<BTreeMap<u64, u64>>,
        percent: Option<[u64; 3]>,
    }

    impl LoadReader for Pretended {
        fn now(&self) -> Moment {
            self.at
        }
        fn processors(&self) -> Option<[u32; 4]> {
            self.ticks
        }
        fn gpu_times(&self) -> Option<BTreeMap<u64, u64>> {
            self.times.clone()
        }
        fn gpu_percent(&self) -> Option<[u64; 3]> {
            self.percent
        }
    }

    struct Watched {
        machine: Pretended,
        meter: Meter,
    }

    impl Watched {
        /// Tenths of a second that the GPU has worked for each connection.
        fn new(times: &[(u64, u64)]) -> Self {
            let mut new = Watched {
                machine: Pretended {
                    at: Moment {
                        awake_ns: 100 * SECOND,
                        elapsed_ns: 900 * SECOND,
                    },
                    ticks: Some([1_000; 4]),
                    ..Pretended::default()
                },
                meter: Meter::default(),
            };
            new.set(Some(times));
            assert_eq!(new.look(), Sample::default(), "nothing to compare with");
            new
        }

        fn set(&mut self, times: Option<&[(u64, u64)]>) {
            let ns = |&(id, tenths)| (id, tenths * SECOND / 10);
            self.machine.times = times.map(|times| times.iter().map(ns).collect());
        }

        fn look(&mut self) -> Sample {
            self.meter.next(&self.machine)
        }

        fn after(&mut self, ms: u64) -> Sample {
            self.machine.at.awake_ns += ms * 1_000_000;
            self.machine.at.elapsed_ns += ms * 1_000_000;
            self.look()
        }

        fn gpu_after(&mut self, ms: u64, times: &[(u64, u64)]) -> Option<f64> {
            self.set(Some(times));
            let sample = self.after(ms);
            let by = sample.gpu_pct.map(|_| GpuBy::Programs);
            assert_eq!(sample.gpu_by, by);
            sample.gpu_pct
        }
    }

    #[test]
    fn what_the_gpu_does_for_all_programs_is_added_up() {
        let mut gpu = Watched::new(&[(1, 500), (2, 70)]);
        assert_eq!(gpu.gpu_after(1_000, &[(1, 502), (2, 73)]), Some(50.0));
        // Not always exactly a second.
        assert_eq!(gpu.gpu_after(1_250, &[(1, 502), (2, 78)]), Some(40.0));
        // Nothing done is really nothing.
        assert_eq!(gpu.gpu_after(1_000, &[(1, 502), (2, 78)]), Some(0.0));
        // Several of them at the same time.
        assert_eq!(gpu.gpu_after(1_000, &[(1, 510), (2, 86)]), Some(100.0));
    }

    #[test]
    fn programs_come_and_go() {
        let mut gpu = Watched::new(&[(1, 500), (2, 70)]);
        // The one with the most has ended. The sum is far smaller than before.
        assert_eq!(gpu.gpu_after(1_000, &[(2, 71)]), Some(10.0));
        // A new one: all that it has done is new.
        assert_eq!(gpu.gpu_after(1_000, &[(2, 71), (3, 4)]), Some(40.0));
        // The same process has let go of its connection and has another one.
        assert_eq!(gpu.gpu_after(1_000, &[(2, 71), (4, 2)]), Some(20.0));
        // A number that has become smaller begins anew.
        assert_eq!(gpu.gpu_after(1_000, &[(2, 3), (4, 2)]), Some(30.0));
        // All of them are gone, and that can be read.
        assert_eq!(gpu.gpu_after(1_000, &[]), Some(0.0));
    }

    #[test]
    fn a_time_asleep_does_not_count() {
        let mut gpu = Watched::new(&[(1, 500)]);
        gpu.machine.at.elapsed_ns += 3_600 * SECOND;
        gpu.set(Some(&[(1, 505)]));
        assert_eq!(gpu.after(1_000), Sample::default());
        assert_eq!(gpu.gpu_after(1_000, &[(1, 506)]), Some(10.0));
        // Asked twice at the very same time.
        assert_eq!(gpu.look(), Sample::default());
    }

    #[test]
    fn what_macos_says_is_only_used_if_the_programs_cannot_be_read() {
        let mut gpu = Watched::new(&[(1, 500)]);
        gpu.machine.percent = Some([88, 80, 3]);
        assert_eq!(gpu.gpu_after(1_000, &[(1, 505)]), Some(50.0));
        gpu.set(None);
        let sample = gpu.after(1_000);
        let expected = (Some(88.0), Some(GpuBy::System));
        assert_eq!((sample.gpu_pct, sample.gpu_by), expected);
        gpu.machine.percent = Some([140, 80, 3]);
        assert_eq!(gpu.after(1_000).gpu_pct, Some(100.0));
        // It is back, and has to begin anew.
        assert_eq!(gpu.gpu_after(1_000, &[(1, 520)]), None);
        assert_eq!(gpu.gpu_after(1_000, &[(1, 521)]), Some(10.0));
        // Neither of them.
        gpu.set(None);
        gpu.machine.percent = None;
        let sample = gpu.after(1_000);
        assert_eq!((sample.gpu_pct, sample.gpu_by), (None, None));
        assert_eq!(sample.ms, 1_000, "the processor can still be read");
    }

    #[test]
    fn macos_has_to_say_0_five_times_in_a_row() {
        let mut gpu = Watched::new(&[]);
        gpu.set(None);
        let mut said = |percent| {
            gpu.machine.percent = percent;
            gpu.after(1_000).gpu_pct
        };
        for _ in 0..2 {
            for _ in 0..4 {
                assert_eq!(said(Some([0, 0, 0])), None);
            }
            // One of its parts was busy, so the 0 of the whole is one.
            assert_eq!(said(Some([0, 0, 1])), Some(0.0));
        }
        for _ in 0..4 {
            assert_eq!(said(Some([0, 0, 0])), None);
        }
        for _ in 0..9 {
            assert_eq!(said(Some([0, 0, 0])), Some(0.0));
        }
        assert_eq!(said(Some([7, 0, 0])), Some(7.0));
        assert_eq!(said(Some([0, 0, 0])), None);
    }

    #[test]
    fn the_processors_are_busy_whenever_they_are_not_idle() {
        let mut cpu = Watched::new(&[]);
        let mut said = |ticks| {
            cpu.machine.ticks = ticks;
            cpu.after(1_000).cpu_pct
        };
        assert_eq!(said(Some([1_010, 1_005, 1_080, 1_005])), Some(20.0));
        // They have not been counted anew since the last time.
        assert_eq!(said(Some([1_010, 1_005, 1_080, 1_005])), None);
        assert_eq!(said(Some([u32::MAX, 1_005, 1_080, 1_005])), Some(100.0));
        // After the highest number comes 0.
        assert_eq!(said(Some([29, 1_005, 1_100, 1_005])), Some(60.0));
        assert_eq!(said(None), None);
        assert_eq!(said(Some([30, 1_005, 1_100, 1_005])), None);
        assert_eq!(said(Some([31, 1_005, 1_100, 1_005])), Some(100.0));
    }

    fn sample(ms: u64, cpu: Option<f64>, gpu: Option<(f64, GpuBy)>) -> Sample {
        Sample {
            ms,
            cpu_pct: cpu,
            gpu_pct: gpu.map(|(pct, _)| pct),
            gpu_by: gpu.map(|(_, by)| by),
        }
    }

    #[test]
    fn a_run_keeps_its_average_and_its_highest() {
        let mut all = Tallies::default();
        assert_eq!(all.sum_up(false), None);
        assert!(all.sum_up(true).unwrap().incomplete, "this much is known");
        all.add(&Sample::default());
        assert_eq!(all.sum_up(false), None, "nothing was read");
        all.add(&sample(1_000, Some(10.0), Some((90.0, GpuBy::Programs))));
        all.add(&sample(3_000, Some(50.0), Some((50.0, GpuBy::Programs))));
        all.add(&sample(1_000, None, None));
        let busy = |mean_pct, max_pct, secs| {
            Some(Busy {
                mean_pct,
                max_pct,
                secs,
            })
        };
        let expected = RunLoad {
            cpu: busy(40.0, 50.0, 4),
            gpu: busy(60.0, 90.0, 4),
            gpu_by_macos: None,
            incomplete: false,
        };
        assert_eq!(all.sum_up(false), Some(expected.clone()));
        // The two ways of reading the GPU are never mixed.
        all.add(&sample(2_000, Some(40.0), Some((80.0, GpuBy::System))));
        let expected = RunLoad {
            cpu: busy(40.0, 50.0, 6),
            gpu_by_macos: busy(80.0, 80.0, 2),
            incomplete: true,
            ..expected
        };
        assert_eq!(all.sum_up(true), Some(expected));
    }

    #[test]
    fn what_is_not_known_is_left_out_of_the_ledger() {
        let mut all = Tallies::default();
        all.add(&sample(1_000, Some(10.0), None));
        let text = serde_json::to_string(&all.sum_up(false).unwrap()).unwrap();
        assert_eq!(text, r#"{"cpu":{"mean_pct":10.0,"max_pct":10.0,"secs":1}}"#);
        let back: RunLoad = serde_json::from_str(&text).unwrap();
        assert_eq!(Some(back), all.sum_up(false));
    }
}
