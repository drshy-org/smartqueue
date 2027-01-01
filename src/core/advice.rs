//! What earlier runs of the same kind of job tell: whether it asks for too much
//! memory or too little, and whether two at once get anything done sooner.
//!
//! Only to be read. It is no alarm, and it changes nothing about any job.

/// A kind is a word that people choose for jobs that do the same work.
const LONGEST_KIND: usize = 64;

/// What is wrong with it, if anything is.
pub fn check_kind(kind: &str) -> Result<(), String> {
    if kind.trim().is_empty() || kind.trim() != kind {
        return Err("the kind is empty, or has blanks around it".into());
    }
    if kind.chars().count() > LONGEST_KIND || kind.chars().any(char::is_control) {
        return Err(format!(
            "the kind can have at most {LONGEST_KIND} characters, and no line breaks"
        ));
    }
    Ok(())
}

/// The latest runs count, but not fewer than the second number.
pub const PEAKS: usize = 10;
pub const FEWEST_PEAKS: usize = 3;
const GB: u64 = 1_024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Memory {
    /// So many runs are known, which is too few.
    Unknown {
        runs: usize,
    },
    Fine,
    Better {
        /// The most that any of them has used.
        most_mb: u64,
        runs: usize,
        ask_gb: u64,
    },
}

/// `peaks`: the most that each of the successful runs has used, the latest
/// first. `all_mb`: no job can ask for more.
pub fn memory(need_mb: u64, all_mb: u64, peaks: &[u64]) -> Memory {
    let last = &peaks[..peaks.len().min(PEAKS)];
    let Some(&most_mb) = last.iter().max().filter(|_| last.len() >= FEWEST_PEAKS) else {
        return Memory::Unknown { runs: last.len() };
    };
    // A little more than ever, as whole gigabytes.
    let ask_gb = (most_mb * 115).div_ceil(100 * GB).min(all_mb / GB);
    let ask_mb = ask_gb * GB;
    let is_far_too_much = need_mb * 4 >= ask_mb * 5 && need_mb >= ask_mb + 2 * GB;
    let is_too_little = need_mb < most_mb && need_mb < ask_mb;
    if is_too_little || is_far_too_much {
        Memory::Better {
            most_mb,
            runs: last.len(),
            ask_gb,
        }
    } else {
        Memory::Fine
    }
}

/// From when to when something ran, by the clock on the wall.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub from: i64,
    pub to: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Other {
    pub span: Span,
    pub same_kind: bool,
}

/// The latest runs of either sort count, but not fewer than the second number.
const TIMES: usize = 20;
const FEWEST_TIMES: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slower {
    pub alone_ms: i64,
    pub alone_runs: usize,
    pub both_ms: i64,
    pub both_runs: usize,
}

/// Whether two of a kind at the same time take at least twice as long as one
/// alone. `runs`: those that have succeeded with the present macOS, the latest
/// first. `others`: for each of them everything else that the queue ran then.
pub fn together(runs: &[(Span, Vec<Other>)]) -> Option<Slower> {
    let (mut alone, mut both) = (Vec::new(), Vec::new());
    for (span, others) in runs {
        let length = span.to - span.from;
        if length <= 0 {
            continue;
        }
        let mostly = |ms: i64| ms * 10 >= length * 9;
        let (with_nobody, with_one) = company(*span, others);
        if mostly(with_nobody) {
            alone.push(length);
        } else if mostly(with_one) {
            both.push(length);
        }
    }
    alone.truncate(TIMES);
    both.truncate(TIMES);
    if alone.len().min(both.len()) < FEWEST_TIMES {
        return None;
    }
    let slower = Slower {
        alone_runs: alone.len(),
        both_runs: both.len(),
        alone_ms: median(alone),
        both_ms: median(both),
    };
    (slower.both_ms >= 2 * slower.alone_ms).then_some(slower)
}

/// For how long nobody else was there, and for how long there was exactly one,
/// of the same kind.
fn company(span: Span, others: &[Other]) -> (i64, i64) {
    let mut changes = vec![(span.from, 0, 0), (span.to, 0, 0)];
    for other in others {
        let from = other.span.from.max(span.from);
        let to = other.span.to.min(span.to);
        if from < to {
            let same = i32::from(other.same_kind);
            changes.push((from, 1, same));
            changes.push((to, -1, -same));
        }
    }
    changes.sort_unstable();
    let (mut there, mut same) = (0, 0);
    let (mut with_nobody, mut with_one) = (0, 0);
    for pair in changes.windows(2) {
        there += pair[0].1;
        same += pair[0].2;
        let ms = pair[1].0 - pair[0].0;
        match (there, same) {
            (0, _) => with_nobody += ms,
            (1, 1) => with_one += ms,
            _ => {}
        }
    }
    (with_nobody, with_one)
}

fn median(mut of: Vec<i64>) -> i64 {
    of.sort_unstable();
    let middle = of.len() / 2;
    if of.len().is_multiple_of(2) {
        i64::midpoint(of[middle - 1], of[middle])
    } else {
        of[middle]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;

    #[test]
    fn kinds_are_short_words() {
        for good in ["a", "build page", "é", "x/y:z", &"k".repeat(64)] {
            assert!(check_kind(good).is_ok(), "{good}");
        }
        for bad in ["", " ", " a", "a ", "a\nb", "a\u{7}", &"k".repeat(65)] {
            assert!(check_kind(bad).is_err(), "{bad}");
        }
    }

    const ALL: u64 = 100 * GB;

    #[test]
    fn too_much_and_too_little_memory() {
        let peaks = [10 * GB, 12 * GB, 9 * GB];
        let better = Memory::Better {
            most_mb: 12 * GB,
            runs: 3,
            ask_gb: 14,
        };
        for need_gb in [30, 8, 11, 18] {
            assert_eq!(memory(need_gb * GB, ALL, &peaks), better, "{need_gb}");
        }
        for need_gb in [12, 14, 17] {
            assert_eq!(memory(need_gb * GB, ALL, &peaks), Memory::Fine, "{need_gb}");
        }
        // A quarter more, but only a little in all.
        assert_eq!(memory(3 * GB, ALL, &[900; 3]), Memory::Fine);
        assert_ne!(memory(4 * GB, ALL, &[900; 3]), Memory::Fine);
        // More than 2 GB, but not a quarter.
        assert_eq!(memory(42 * GB, ALL, &[30_000; 3]), Memory::Fine);
        // Nobody can ask for more than there is.
        let most = |need_gb| memory(need_gb * GB, 54 * GB + 500, &[50 * GB; 3]);
        assert!(matches!(most(45), Memory::Better { ask_gb: 54, .. }));
        assert_eq!(most(54), Memory::Fine);
        assert_eq!(memory(20 * GB, 20 * GB, &[21 * GB; 3]), Memory::Fine);
    }

    #[test]
    fn only_the_last_ten_runs_count_and_three_are_needed() {
        assert_eq!(memory(1, ALL, &[]), Memory::Unknown { runs: 0 });
        assert_eq!(memory(1, ALL, &[5_000; 2]), Memory::Unknown { runs: 2 });
        let mut peaks = vec![1_000; 10];
        peaks.push(50_000);
        assert_eq!(memory(1_100, ALL, &peaks), Memory::Fine);
        peaks.remove(0);
        assert_ne!(memory(1_100, ALL, &peaks), Memory::Fine);
    }

    fn other(from: i64, to: i64, same_kind: bool) -> Other {
        Other {
            span: Span { from, to },
            same_kind,
        }
    }

    /// One that takes so long, next to these.
    fn run(ms: i64, others: &[Other]) -> (Span, Vec<Other>) {
        (Span { from: 0, to: ms }, others.to_vec())
    }

    fn with_one(ms: i64) -> (Span, Vec<Other>) {
        run(ms, &[other(-1_000, ms + 1_000, true)])
    }

    #[test]
    fn two_at_once_that_take_twice_as_long_are_no_gain() {
        let both = |ms| {
            let mut runs = vec![run(MINUTE, &[]); 6];
            runs.extend(vec![with_one(ms); 8]);
            together(&runs)
        };
        let slower = Slower {
            alone_ms: MINUTE,
            alone_runs: 6,
            both_ms: 126_000,
            both_runs: 8,
        };
        assert_eq!(both(126_000), Some(slower));
        assert!(both(120_000).is_some());
        assert_eq!(both(119_999), None);
    }

    #[test]
    fn five_of_either_sort_are_needed_and_the_last_twenty_count() {
        for (alone, both, says) in [(5, 5, true), (4, 9, false), (9, 4, false)] {
            let mut runs = vec![run(MINUTE, &[]); alone];
            runs.extend(vec![with_one(3 * MINUTE); both]);
            assert_eq!(together(&runs).is_some(), says, "{alone} {both}");
        }
        // Long ago it was different.
        let mut runs = vec![run(MINUTE, &[]); 5];
        runs.extend(vec![with_one(MINUTE); 20]);
        runs.extend(vec![with_one(9 * MINUTE); 90]);
        assert_eq!(together(&runs), None);
    }

    #[test]
    fn whoever_had_other_company_counts_for_neither() {
        let alone = vec![run(MINUTE, &[]); 5];
        let long = 3 * MINUTE;
        for (others, counts) in [
            (vec![other(0, long, true)], true),
            (vec![other(0, long, false)], false),
            (vec![other(0, long, true), other(0, long, false)], false),
            (vec![other(0, long, true), other(0, long, true)], false),
            // Two, one right after the other.
            (vec![other(-9, 9_000, true), other(9_000, long, true)], true),
            // Nine tenths of the time, and a little less.
            (vec![other(0, long * 9 / 10, true)], true),
            (vec![other(0, long * 9 / 10 - 1, true)], false),
            (vec![other(0, long, true), other(0, long / 10, false)], true),
            // Somebody who has been there before or after does not matter.
            (vec![other(-5, 0, true), other(long, long + 5, true)], false),
        ] {
            let mut runs = alone.clone();
            runs.extend(vec![run(long, &others); 5]);
            assert_eq!(together(&runs).is_some(), counts, "{others:?}");
        }
        // Nor does it change what "alone" means.
        let nearly = run(MINUTE, &[other(0, MINUTE / 10, false)]);
        let mut runs = vec![nearly; 5];
        runs.extend(vec![with_one(long); 5]);
        assert!(together(&runs).is_some());
        // The clock on the wall can be set back.
        runs.insert(0, run(-5, &[]));
        assert!(together(&runs).is_some());
    }

    #[test]
    fn one_strange_run_does_not_change_the_middle() {
        assert_eq!(median(vec![5, 1, 900]), 5);
        assert_eq!(median(vec![4, 1, 900, 8]), 6);
    }
}
