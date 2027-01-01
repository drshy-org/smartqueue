//! One thing goes wrong, at every single moment of a story in turn: the
//! scheduler dies, the disk is full, the ledger refuses a change or takes it
//! too late. The random lives come across most moments, but nobody knows which
//! ones they have missed.

use std::ops::RangeInclusive;

use super::*;
use crate::sched::NoStart;

/// What has to have become of a job, whatever has gone wrong meanwhile.
struct End {
    state: State,
    /// How often its command was started.
    starts: RangeInclusive<u32>,
    memory_stops: u32,
    interruptions: u32,
}

const fn end(state: State, starts: u32) -> End {
    End {
        state,
        starts: starts..=starts,
        memory_stops: 0,
        interruptions: 0,
    }
}

struct Story {
    what: &'static str,
    play: fn(&mut Life),
    ends: fn(&World) -> Vec<End>,
}

fn small(name: &str, need_mb: u64) -> NewJob {
    job(name, need_mb)
}

impl Life {
    fn on_a_small_machine(mishaps: Mishaps) -> Life {
        let mut life = quiet();
        life.rules = quick_rules();
        life.world(|w| {
            w.total_mb = TOTAL_MB;
            w.mishaps = mishaps;
        });
        life
    }

    /// Time goes by, whoever dies meanwhile. Whatever the ledger says has to be
    /// true all the time.
    fn go_on(&mut self, secs: u64) {
        for _ in 0..secs {
            self.pass_with_crashes(1);
            self.world(|w| {
                for entry in w.ledger.values() {
                    let (id, state) = (entry.job.id, entry.job.state);
                    // Run 0 is a stranger who only holds the lock.
                    let runs = w.runs.iter().any(|r| r.job == id && r.n > 0 && r.is_copy());
                    assert!(
                        !(runs
                            && (state.is_finished() || state == Queued && entry.attempt.is_none())),
                        "job {id} is said to be {state:?}, and it runs"
                    );
                }
            });
        }
    }

    fn go_on_until(&mut self, what: &str, is_so: impl Fn(&World) -> bool) {
        for _ in 0..300 {
            if self.world(|w| is_so(w)) {
                return;
            }
            self.go_on(1);
        }
        let known = self.world(|w| format!("{:#?}\n{:#?}", w.ledger, w.runs));
        panic!("it never came to that: {what}\n{known}");
    }

    /// Like everybody who is careful: whoever hears nothing, or that it could
    /// not be saved, asks for the same once more.
    fn insist<T>(&mut self, ask: impl Fn(&mut Sched) -> Result<T, Refusal>) -> T {
        for _ in 0..60 {
            match self.with(&ask) {
                Some(Ok(answer)) => return answer,
                None | Some(Err(Refusal::CannotSave(_) | Refusal::Slow)) => self.go_on(1),
                Some(Err(other)) => panic!("refused: {other:?}"),
            }
        }
        panic!("nobody has listened for a minute");
    }

    fn hand_in(&mut self, new: &NewJob) -> JobId {
        let submit = |s: &mut Sched| s.submit(new.clone(), Box::new(|_, _, _| Ok(())));
        let id = self.insist(submit).entry.job.id;
        let known = self.world(|w| w.ledger.get(&id).map(|e| e.job.request_id.clone()));
        assert_eq!(known.as_ref(), Some(&new.request_id), "accepted and lost");
        id
    }

    fn let_end(&mut self, id: JobId) {
        self.world(|w| w.done.insert(id));
        self.go_on_until("it ends", |w| w.ledger[&id].job.state.is_finished());
    }

    fn told(id: JobId, n: usize) -> impl Fn(&World) -> bool {
        move |w| w.runs.iter().filter(|r| r.job == id && r.told).count() == n
    }

    /// Memory runs out until the job has been told to stop.
    fn run_out_of_memory(&mut self, id: JobId, times: usize) {
        self.squeeze(100);
        self.go_on_until("it is told", Self::told(id, times));
        self.relax();
    }
}

fn has_run(id: JobId, times: u32) -> impl Fn(&World) -> bool {
    move |w| {
        let runs = w.runs.iter().filter(|r| r.job == id);
        w.ledger[&id].job.state == Running
            && runs.filter(|r| !r.members.is_empty()).count() == 1
            && w.starts.get(&id) == Some(&times)
    }
}

const STORIES: &[Story] = &[
    Story {
        what: "two run together, and a third one has to wait for them",
        // Which two is not certain: whoever had to start again may be passed.
        play: |life| {
            let jobs = [("a", 3_000), ("b", 3_000), ("c", 5_000)];
            let ids = jobs.map(|(name, mb)| life.hand_in(&small(name, mb)));
            life.go_on_until("two run", |w| {
                ids.iter().filter(|&&id| has_run(id, 1)(w)).count() == 2
            });
            life.go_on(15);
            let running = life.states().iter().filter(|&&s| s == Running).count();
            assert_eq!(running, 2, "there is no room for all of them");
            life.world(|w| w.done.extend(ids));
            for id in ids {
                life.let_end(id);
            }
        },
        ends: |_| vec![end(Succeeded, 1), end(Succeeded, 1), end(Succeeded, 1)],
    },
    Story {
        what: "memory runs out, and it runs again",
        play: |life| {
            let a = life.hand_in(&small("a", 3_000));
            life.go_on_until("it runs", has_run(a, 1));
            life.run_out_of_memory(a, 1);
            life.go_on_until("it runs again", has_run(a, 2));
            life.let_end(a);
        },
        ends: |_| {
            vec![End {
                memory_stops: 1,
                ..end(Succeeded, 2)
            }]
        },
    },
    Story {
        what: "one is cancelled while it runs, one while it waits",
        play: |life| {
            let a = life.hand_in(&small("a", 5_000));
            life.go_on_until("the first one runs", has_run(a, 1));
            let b = life.hand_in(&small("b", 5_000));
            life.insist(|s| s.set_level(b, Level::High, "tests"));
            assert_eq!(
                life.world(|w| w.ledger[&b].job.level_set),
                Some(Level::High)
            );
            life.insist(|s| s.cancel(b, "tests", false));
            assert_eq!(life.states()[1], Cancelled);
            life.insist(|s| s.cancel(a, "tests", false));
            life.go_on_until("it is over", is(a, Cancelled));
        },
        ends: |_| vec![end(Cancelled, 1), end(Cancelled, 0)],
    },
    Story {
        what: "one is cancelled while it starts",
        play: |life| {
            let a = life.hand_in(&small("a", 5_000));
            life.with(Scheduler::tick);
            life.insist(|s| s.cancel(a, "tests", false));
            life.go_on_until("it is over", is(a, Cancelled));
        },
        ends: |_| {
            vec![End {
                starts: 0..=1,
                ..end(Cancelled, 0)
            }]
        },
    },
    Story {
        what: "a GPU job does not listen, and somebody insists",
        play: |life| {
            life.world(|w| w.deaf.insert(1));
            let a = life.hand_in(&gpu("a", 3_000));
            life.go_on_until("it runs", has_run(a, 1));
            life.insist(|s| s.cancel(a, "tests", false));
            life.go_on(20);
            assert_eq!(life.states(), [Stopping]);
            life.world(|w| assert!(w.runs.iter().any(Run::is_copy), "nobody has insisted"));
            life.insist(|s| s.cancel(a, "tests", true));
            life.go_on_until("it is over", is(a, Cancelled));
        },
        ends: |_| vec![end(Cancelled, 1)],
    },
    Story {
        what: "cancelled, and run once more with more memory",
        play: |life| {
            let a = life.hand_in(&small("a", 3_000));
            life.go_on_until("it runs", has_run(a, 1));
            life.insist(|s| s.cancel(a, "tests", false));
            life.go_on_until("it is over", is(a, Cancelled));
            let seen = life.world(|w| w.ledger[&a].job.last_attempt);
            let wish = Retry {
                seen: Some(seen),
                need_mb: Some(4_000),
                ..Retry::default()
            };
            life.insist(|s| s.retry(a, wish.clone()));
            life.go_on_until("it runs again", has_run(a, 2));
            assert_eq!(life.world(|w| w.ledger[&a].job.need_mb), 4_000);
            life.let_end(a);
        },
        ends: |_| vec![end(Succeeded, 2)],
    },
    Story {
        what: "the machine restarts properly while a GPU job runs",
        play: |life| {
            let a = life.hand_in(&gpu("a", 3_000));
            life.go_on_until("it runs", has_run(a, 1));
            life.with(|s| s.shut_down().is_ok());
            life.killed();
            life.world(World::reboot);
            life.go_on(5);
            life.world(|w| w.done.insert(a));
            life.go_on_until("it is over", |w| w.ledger[&a].job.state.is_finished());
        },
        // If the end was not written down, nobody can say that it was a proper
        // one, and the job is not repeated.
        ends: |w| {
            let run = if w.gpu_past.crashes.is_empty() {
                end(Succeeded, 2)
            } else {
                end(Interrupted, 1)
            };
            vec![End {
                interruptions: 1,
                ..run
            }]
        },
    },
    Story {
        what: "the machine goes down while a GPU job runs",
        play: |life| {
            let a = life.hand_in(&gpu("a", 3_000));
            life.go_on_until("it runs", has_run(a, 1));
            life.killed();
            life.world(World::reboot);
            life.go_on_until("somebody says so", is(a, Interrupted));
            assert_eq!(life.world(|w| w.gpu_past.crashes.len()), 1);
            let gpu = life.insist(|s| Ok(s.machine())).gpu;
            assert_eq!(gpu.slots, 1, "{}", gpu.why);
            life.insist(|s| s.gpu_resume(true, "tests"));
            let gpu = life.insist(|s| Ok(s.machine())).gpu;
            assert_eq!(gpu.slots, 4, "{}", gpu.why);
        },
        ends: |_| {
            vec![End {
                interruptions: 1,
                ..end(Interrupted, 1)
            }]
        },
    },
    Story {
        what: "a start is refused, because somebody else has the lock",
        play: |life| {
            hold_the_lock_of(life, 1);
            life.world(|w| w.impatient = true);
            let a = life.hand_in(&small("a", 3_000));
            // If nobody came to be refused, whoever has the lock may be the
            // job itself, and it is waited for.
            for _ in 0..20 {
                if life.world(|w| w.seen.refusals == 0) {
                    life.go_on(1);
                }
            }
            let as_usual = life.world(|w| w.mishaps.is_none());
            assert!(!as_usual || life.world(|w| w.seen.refusals > 0));
            life.world(|w| w.runs[0].members.clear());
            life.go_on_until("it runs", has_run(a, 1));
            life.let_end(a);
        },
        ends: |_| vec![end(Succeeded, 1)],
    },
    Story {
        what: "the first supervisor ends before it has done anything",
        play: |life| {
            life.world(|w| w.stillborn.insert(1));
            let a = life.hand_in(&small("a", 3_000));
            life.go_on_until("it runs", has_run(a, 1));
            life.let_end(a);
        },
        ends: |_| vec![end(Succeeded, 1)],
    },
    Story {
        what: "the first supervisor is held up until nobody waits for it any more",
        play: |life| {
            life.world(|w| w.held_up_until = w.now + 34_000);
            let a = life.hand_in(&small("a", 3_000));
            life.go_on_until("it runs", has_run(a, 1));
            life.let_end(a);
        },
        ends: |_| vec![end(Succeeded, 1)],
    },
    Story {
        what: "for some seconds macOS has no room for another process",
        play: |life| {
            life.world(|w| w.no_processes = true);
            let a = life.hand_in(&small("a", 3_000));
            life.go_on(8);
            life.world(|w| w.no_processes = false);
            life.go_on_until("it runs", has_run(a, 1));
            life.let_end(a);
        },
        ends: |_| vec![end(Succeeded, 1)],
    },
    Story {
        what: "its supervisor and all that belongs to it are gone at once",
        play: |life| {
            let a = life.hand_in(&small("a", 3_000));
            life.go_on_until("it runs", has_run(a, 1));
            life.world(|w| {
                w.kill_a_supervisor();
                w.runs.iter_mut().for_each(|r| r.members.clear());
            });
            life.go_on_until("it runs again", has_run(a, 2));
            life.let_end(a);
        },
        ends: |_| {
            vec![End {
                interruptions: 1,
                ..end(Succeeded, 2)
            }]
        },
    },
    Story {
        what: "memory runs out three times, and it is given up",
        play: |life| {
            let a = life.hand_in(&small("a", 3_000));
            for times in 1..=3 {
                life.go_on_until("it runs", has_run(a, times));
                life.run_out_of_memory(a, times as usize);
            }
            life.go_on_until("it is given up", is(a, GaveUp));
        },
        ends: |_| {
            vec![End {
                memory_stops: 3,
                ..end(GaveUp, 3)
            }]
        },
    },
    Story {
        what: "it needs more than the limit that it came with",
        play: |life| {
            life.world(|w| w.uses.insert(1, 3_500));
            let a = life.hand_in(&NewJob {
                stop_mb: Some(3_200),
                ..small("a", 3_000)
            });
            life.go_on_until("it is given up", is(a, GaveUp));
        },
        ends: |_| vec![end(GaveUp, 1)],
    },
];

/// How long it took, and how many opportunities there were.
fn play(story: &Story, mishaps: &Mishaps) -> (u64, Life) {
    let mut life = Life::on_a_small_machine(mishaps.clone());
    let begun = life.world(|w| w.now);
    (story.play)(&mut life);
    let took = life.world(|w| w.now) - begun;
    // Long enough for whatever is still to be written down. A warning may stay
    // for a while after it is over, but not for ever.
    let trouble = |life: &mut Life| life.with(|s| s.trouble().map(str::to_owned)).flatten();
    life.go_on(10);
    let begun = life.world(|w| w.now);
    while (!life.alarms().is_empty() || trouble(&mut life).is_some())
        && life.world(|w| w.now) < begun + NoStart::LATELY_MS
    {
        life.go_on(1);
    }
    assert_eq!(trouble(&mut life), None);
    let alarms = life.alarms();
    assert!(alarms.is_empty(), "there is still a warning: {alarms:?}");
    // More often if it could not even begin with a full disk.
    let died = life.world(|w| w.seen.deaths as usize >= w.mishaps.deaths.len());
    assert!(died, "it did not die when it should have");
    life.world(|w| {
        let ends = (story.ends)(w);
        assert_eq!(w.ledger.len(), ends.len(), "{:#?}", w.ledger);
        for (entry, end) in w.ledger.values().zip(ends) {
            let (id, job) = (entry.job.id, &entry.job);
            let starts = w.starts.get(&id).copied().unwrap_or(0);
            assert!(
                job.state == end.state
                    && end.starts.contains(&starts)
                    && job.memory_stops == end.memory_stops
                    && job.interruptions == end.interruptions
                    && !job.left_behind,
                "its command was started {starts} times: {entry:#?}"
            );
            assert!(!entry.attempt.as_ref().is_some_and(Attempt::is_active));
        }
        for run in &w.runs {
            let gone = run.members.is_empty() && run.supervisor.is_none();
            assert!(gone, "something is left behind: {run:?}");
        }
    });
    (took, life)
}

/// Try it, and say which one it was if that fails.
fn check(story: &Story, mishaps: &Mishaps, failed: &mut Vec<String>) -> u64 {
    let played = catch_unwind(AssertUnwindSafe(|| play(story, mishaps).0));
    played.unwrap_or_else(|why| {
        let text = why.downcast_ref::<String>().cloned();
        let text = text.or_else(|| why.downcast_ref::<&str>().map(ToString::to_string));
        failed.push(format!(
            "{}, with {mishaps:?}: {}",
            story.what,
            text.unwrap_or_default()
        ));
        0
    })
}

/// Play every story with each of these.
fn try_all(plans: impl Fn(Counts) -> Vec<Mishaps>) {
    let mut failed = Vec::new();
    for story in STORIES {
        let (usual_ms, life) = play(story, &Mishaps::default());
        let counts = life.world(|w| w.counts);
        let plans = plans(counts);
        let longest_ms = plans.iter().map(|p| check(story, p, &mut failed)).max();
        println!(
            "{}: {counts:?}, tried {} times, {} s, {} s at most",
            story.what,
            plans.len(),
            usual_ms / 1_000,
            longest_ms.unwrap_or(0) / 1_000,
        );
    }
    let shown: Vec<String> = failed
        .iter()
        .take(8)
        .map(|f| f.chars().take(130 + 170).collect())
        .collect();
    assert!(
        failed.is_empty(),
        "{} went wrong, the first of them: {}",
        failed.len(),
        shown.join("\n\n")
    );
}

/// Whoever was about to start is still about to when the next one looks.
#[test]
fn the_scheduler_may_die_at_every_single_moment() {
    try_all(|counts| {
        let plan = |k| Mishaps {
            deaths: vec![k],
            is_back_at_once: true,
            ..Mishaps::default()
        };
        (1..=counts.moments).map(plan).collect()
    });
}

/// Not in the longest stories, where almost all moments are the same.
#[test]
fn the_scheduler_may_die_at_every_moment_and_be_away_for_a_while() {
    try_all(|counts| {
        let plan = |k| Mishaps {
            deaths: vec![k],
            ..Mishaps::default()
        };
        let last = if counts.moments < 1_000 {
            counts.moments
        } else {
            0
        };
        (1..=last).map(plan).collect()
    });
}

#[test]
fn the_disk_may_be_full_at_every_single_write() {
    try_all(|counts| {
        let plan = |k| Mishaps {
            full_disk: Some(k),
            ..Mishaps::default()
        };
        (1..=counts.writes).map(plan).collect()
    });
}

#[test]
fn the_ledger_may_refuse_every_single_change() {
    try_all(|counts| {
        let plan = |k| Mishaps {
            refusal: Some(k),
            ..Mishaps::default()
        };
        (1..=counts.changes).map(plan).collect()
    });
}

#[test]
fn the_ledger_may_be_late_with_every_single_change() {
    try_all(|counts| {
        let plan = |k, is_taken| Mishaps {
            delay: Some((k, is_taken)),
            ..Mishaps::default()
        };
        let both = |k| [plan(k, true), plan(k, false)];
        (1..=counts.changes).flat_map(both).collect()
    });
}
