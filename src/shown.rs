//! What is only kept to be shown, for whoever asks for it.
//!
//! A thread of its own reads it from the ledger, beside the one that the
//! scheduler has. However long that takes, no job starts or stops later.

use std::io;
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use crate::core::advice::{self, Memory};
use crate::core::load::RunLoad;
use crate::core::model::{Job, JobId};
use crate::core::rules::Rules;
use crate::core::shares::GPU;
use crate::core::units::size;
use crate::paths::Home;
use crate::ports::{Past, StoreError};
use crate::sqlite::Reader;

type Question = Box<dyn FnOnce(&Home) + Send>;

/// Nobody waits longer for any of it. Then the answer goes without.
const PATIENCE: Duration = Duration::from_secs(2);
/// About so many kinds `machine` has something to say at most.
const KINDS: u32 = 10;

#[derive(Clone)]
pub struct Shown(Sender<Question>);

impl Shown {
    pub fn new(home: &Home) -> io::Result<Self> {
        let (ask, inbox) = channel::<Question>();
        let home = home.clone();
        let work = move || inbox.iter().for_each(|question| question(&home));
        std::thread::Builder::new()
            .name("shown".into())
            .spawn(work)?;
        Ok(Shown(ask))
    }

    fn ask<T: Send + 'static>(
        &self,
        what: impl FnOnce(&Reader) -> Result<T, StoreError> + Send + 'static,
    ) -> Option<T> {
        let (tell, answer) = channel();
        let question = move |home: &Home| {
            let found = Reader::open(home).and_then(|reader| what(&reader));
            let _ = tell.send(found.ok());
        };
        self.0.send(Box::new(question)).ok()?;
        answer.recv_timeout(PATIENCE).ok().flatten()
    }

    /// What the machine was like during this run.
    pub fn load(&self, job: JobId, n: u32) -> Option<RunLoad> {
        self.ask(move |ledger| ledger.load(job, n)).flatten()
    }

    /// What earlier runs of the same kind tell about this job.
    pub fn advice(&self, job: Job, rules: Rules) -> Vec<Advice> {
        let Some(kind) = job.kind.clone() else {
            return Vec::new();
        };
        let past = self.ask(move |ledger| ledger.past(&kind));
        past.map_or_else(Vec::new, |past| advice(&job, &past, &rules))
    }

    /// The same for the kinds that were submitted last, as far as there is
    /// anything to say.
    pub fn all_advice(&self, rules: Rules) -> Vec<(Job, Vec<Advice>)> {
        let found = self.ask(move |ledger| {
            let mut all = Vec::new();
            for job in ledger.kinds(KINDS)? {
                let past = ledger.past(job.kind.as_deref().unwrap_or_default())?;
                let mut advice = advice(&job, &past, &rules);
                advice.retain(|a| a.is_known);
                if !advice.is_empty() {
                    all.push((job, advice));
                }
            }
            Ok(all)
        });
        found.unwrap_or_default()
    }
}

/// One line for people.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advice {
    /// Whether it says anything, or only that nobody knows yet.
    pub is_known: bool,
    pub text: String,
}

fn advice(job: &Job, past: &Past, rules: &Rules) -> Vec<Advice> {
    let memory = match advice::memory(job.need_mb, rules.most_mb(), &past.peaks_mb) {
        Memory::Fine => None,
        // Then these do not tell the whole truth, and how much it was is not sure.
        Memory::Better { most_mb, .. } if past.at_least_mb > most_mb => None,
        Memory::Unknown { runs } => Some(Advice {
            is_known: false,
            text: format!(
                "memory: not enough data yet ({runs} of {} successful runs of this kind)",
                advice::FEWEST_PEAKS
            ),
        }),
        Memory::Better {
            most_mb,
            runs,
            ask_gb,
        } => Some(Advice {
            is_known: true,
            text: format!(
                "memory: it asks for {}, but the last {runs} successful runs of this kind used at most {}; {ask_gb} GB would be about right",
                size(job.need_mb),
                size(most_mb)
            ),
        }),
    };
    // Whoever takes more than half of something is never next to another one of
    // its kind anyway.
    let is_apart = job.shares.iter().any(|(name, &share)| {
        let total = rules.shares.get(name);
        total.is_some_and(|&total| u64::from(share) * 2 > u64::from(total))
    });
    let slower = advice::together(&past.runs).filter(|_| !is_apart);
    let together = slower.map(|s| {
        let apart = match rules.shares.get(GPU) {
            Some(all) if job.shares.contains_key(GPU) => {
                format!("`--share {GPU}={all}` keeps them apart")
            }
            _ => "a share of their own in the settings could keep them apart".into(),
        };
        let secs = |ms: i64| (ms + 500) / 1_000;
        Advice {
            is_known: true,
            text: format!(
                "two at once: it looks as if nothing gets done sooner that way: {} s alone ({} runs), {} s with another one of this kind ({} runs); the amount of work may differ, too; {apart}",
                secs(s.alone_ms),
                s.alone_runs,
                secs(s.both_ms),
                s.both_runs
            ),
        }
    });
    memory.into_iter().chain(together).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::advice::{Other, Span};
    use crate::core::shares::Shares;
    use crate::testing::TempDir;

    fn job(shares: Shares) -> Job {
        Job {
            kind: Some("a".into()),
            need_mb: 45 * 1_024,
            shares,
            ..crate::core::reconcile_tests::job()
        }
    }

    #[test]
    fn advice_can_be_followed_with_these_settings() {
        let mut rules = Rules::for_machine(65_536, 1_000_000);
        let alone = Span {
            from: 0,
            to: 10_000,
        };
        let other = Other {
            span: Span {
                from: 0,
                to: 30_000,
            },
            same_kind: true,
        };
        let with_one = (
            Span {
                from: 0,
                to: 20_000,
            },
            vec![other],
        );
        let mut runs = vec![(alone, vec![]); 5];
        runs.extend(vec![with_one; 5]);
        let mut past = Past {
            peaks_mb: vec![50 * 1_024; 3],
            at_least_mb: 0,
            runs,
        };
        let share = |n| job(Shares::from([("gpu".into(), n)]));
        let said_of = |past: &Past, job: &Job, rules: &Rules| -> Vec<String> {
            let all = advice(job, past, rules);
            all.into_iter().map(|a| a.text).collect()
        };
        let said = |job: &Job, rules: &Rules| said_of(&past, job, rules);
        // More than 54 GB would be refused.
        let text = said(&share(30), &rules);
        assert!(
            text[0].ends_with("; 54 GB would be about right"),
            "{text:?}"
        );
        assert!(
            text[1].ends_with("`--share gpu=100` keeps them apart"),
            "{text:?}"
        );
        rules.shares.insert("gpu".into(), 80);
        let text = said(&share(30), &rules);
        assert!(
            text[1].ends_with("`--share gpu=80` keeps them apart"),
            "{text:?}"
        );
        assert_eq!(said(&share(41), &rules).len(), 1, "they are apart already");
        let text = said(&job(Shares::new()), &rules);
        assert!(text[1].ends_with("could keep them apart"), "{text:?}");
        // One that was not seen all the time counts only if it proves them wrong.
        for (at_least_mb, lines) in [(50 * 1_024, 2), (50 * 1_024 + 1, 1)] {
            past.at_least_mb = at_least_mb;
            let text = said_of(&past, &job(Shares::new()), &rules);
            assert_eq!(text.len(), lines, "{text:?}");
            assert!(text[lines - 1].starts_with("two at once"), "{text:?}");
        }
    }

    #[test]
    fn whatever_cannot_be_read_is_left_out() {
        let folder = TempDir::new("shown");
        let home = Home::new(folder.path().to_owned());
        let shown = Shown::new(&home).unwrap();
        let rules = Rules::for_machine(65_536, 1_000_000);
        assert_eq!(shown.load(1, 1), None);
        assert!(shown.advice(job(Shares::new()), rules.clone()).is_empty());
        assert!(shown.all_advice(rules).is_empty());
        assert!(
            !home.ledger().exists(),
            "nobody but the scheduler makes one"
        );
        // Nobody waits for a disk that does not answer.
        crate::sqlite::SqliteStore::open(&home, false).unwrap();
        assert_eq!(shown.ask(|_| Ok(7)), Some(7));
        let slow = shown.clone();
        let begun = std::time::Instant::now();
        let hangs = slow.ask(|_| {
            std::thread::sleep(4 * PATIENCE);
            Ok(1)
        });
        assert!(hangs.is_none());
        assert_eq!(shown.load(1, 1), None);
        assert!((2 * PATIENCE..3 * PATIENCE).contains(&begun.elapsed()));
    }
}
