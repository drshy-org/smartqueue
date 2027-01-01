//! Who comes first. Only an order, nothing else: whether a job fits, and what
//! may never happen, is decided in `admission`, whatever comes out here.
//!
//! A rule is a function that looks at one job and returns a number; the
//! smallest goes first. It does not compare two jobs itself. If a comparison
//! contradicts itself, sorting may crash. Numbers never contradict themselves.

use super::model::{JobId, Level};
use super::shares::Shares;

/// What a rule may know about a waiting job. Not its command or environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facts {
    pub id: JobId,
    /// After folders and by hand.
    pub level: Level,
    pub folder: String,
    pub submitter: String,
    pub need_mb: u64,
    /// What it has really used before. The rest of `need_mb` is only a margin.
    pub least_mb: u64,
    pub uses_gpu: bool,
    pub shares: Shares,
    pub can_stop: bool,
    pub waited_ms: u64,
    /// Given when the job was submitted, or retried. Bigger is later.
    pub line_no: i64,
    /// Its place among those whose turn it is, see [`seats`].
    pub place: Option<i64>,
    pub passed_over: u32,
    pub memory_stops: u32,
    /// Something of its own keeps it from starting, and nobody knows for how
    /// long.
    pub held: bool,
}

pub type Rule = fn(&Facts) -> i64;

pub const RULES: [(&str, Rule); 2] = [("level", by_level), ("turns", by_turns)];

fn by_level(job: &Facts) -> i64 {
    job.level as i64
}

/// Whoever submits hundreds of jobs has one of them in line at a time.
fn by_turns(job: &Facts) -> i64 {
    job.place.unwrap_or(i64::MAX)
}

/// The numbers to sort by. First come, first served has the last word.
pub fn key(job: &Facts, rules: &[(&'static str, Rule)]) -> Vec<i64> {
    let first = rules.iter().map(|(_, rule)| rule(job));
    first.chain([job.line_no, job.id]).collect()
}

/// Give a place to one job of every submitter that has none in line, for each
/// level. Places are never taken back: a job whose level changes keeps its
/// own, so its submitter may have two for a while. Whoever cannot start anyway
/// does not keep the others of its submitter from having their turn.
pub fn seats(jobs: &[Facts], last_place: i64) -> Vec<(JobId, i64)> {
    use std::collections::BTreeMap;
    let mut next: BTreeMap<(Level, &str), Option<&Facts>> = BTreeMap::new();
    for job in jobs.iter().filter(|job| !job.held) {
        let first = next.entry((job.level, &job.submitter)).or_insert(Some(job));
        if job.place.is_some() {
            *first = None;
        } else if first.is_some_and(|f| (job.line_no, job.id) < (f.line_no, f.id)) {
            *first = Some(job);
        }
    }
    let mut new: Vec<&Facts> = next.into_values().flatten().collect();
    new.sort_by_key(|job| (job.line_no, job.id));
    new.iter()
        .zip(last_place + 1..)
        .map(|(job, place)| (job.id, place))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn job(id: JobId, submitter: &str, level: Level) -> Facts {
        Facts {
            id,
            level,
            folder: "/".into(),
            submitter: submitter.into(),
            need_mb: 1,
            least_mb: 1,
            uses_gpu: false,
            shares: Shares::new(),
            can_stop: true,
            waited_ms: 0,
            line_no: id,
            place: None,
            passed_over: 0,
            memory_stops: 0,
            held: false,
        }
    }

    /// Let the first in line go until nobody is left.
    fn everyone(mut jobs: Vec<Facts>, names: &[&str]) -> Vec<JobId> {
        let rules: Vec<_> = names
            .iter()
            .map(|n| *RULES.iter().find(|(name, _)| name == n).unwrap())
            .collect();
        let (mut last, mut gone) = (0, Vec::new());
        while !jobs.is_empty() {
            for (id, place) in seats(&jobs, last) {
                last = place;
                jobs.iter_mut().find(|j| j.id == id).unwrap().place = Some(place);
            }
            jobs.sort_by_key(|j| key(j, &rules));
            gone.push(jobs.remove(0).id);
        }
        gone
    }

    #[test]
    fn submitters_take_turns() {
        let normal = Level::Normal;
        let jobs = vec![
            job(1, "a", normal),
            job(2, "a", normal),
            job(3, "a", normal),
            job(4, "b", normal),
            job(5, "c", normal),
            job(6, "b", normal),
        ];
        assert_eq!(
            everyone(jobs.clone(), &["level", "turns"]),
            [1, 4, 5, 2, 6, 3]
        );
        assert_eq!(everyone(jobs, &["level"]), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn levels_come_first_and_each_has_its_own_turns() {
        let jobs = vec![
            job(1, "a", Level::Low),
            job(2, "a", Level::Normal),
            job(3, "a", Level::Normal),
            job(4, "b", Level::Normal),
            job(5, "b", Level::Urgent),
            job(6, "c", Level::High),
        ];
        let by_default = everyone(jobs.clone(), &["level", "turns"]);
        assert_eq!(by_default, [5, 6, 2, 4, 3, 1]);
        // No two places are the same, so the level never gets a say.
        assert_eq!(everyone(jobs.clone(), &["turns", "level"])[0], 1);
        assert_eq!(everyone(jobs, &[]), [1, 2, 3, 4, 5, 6]);
    }

    #[test]
    fn a_place_is_kept_when_the_level_changes() {
        let mut a = job(1, "a", Level::Normal);
        let mut b = job(2, "a", Level::High);
        (a.place, b.place) = (Some(1), Some(2));
        a.level = Level::High;
        let later = job(3, "a", Level::High);
        let new = job(4, "a", Level::Normal);
        let seats = seats(&[a, b, later, new], 7);
        assert_eq!(seats, [(4, 8)], "two of them are in line at `high` already");
    }

    #[test]
    fn those_not_in_line_follow_in_the_order_they_came() {
        let mut jobs = [
            job(9, "a", Level::Normal),
            job(3, "a", Level::Normal),
            job(5, "b", Level::Normal),
        ];
        jobs[2].place = Some(40);
        jobs.sort_by_key(|j| key(j, &RULES));
        let ids: Vec<_> = jobs.iter().map(|j| j.id).collect();
        assert_eq!(ids, [5, 3, 9]);
    }
}
