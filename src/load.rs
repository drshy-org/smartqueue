//! How busy the machine is, second by second.
//!
//! A small process of its own reads it. macOS may take for ever to answer, and
//! a thread that hangs inside the kernel would keep the scheduler from ending,
//! together with its lock. That process ends itself if it gets stuck or if
//! nobody listens any more, so nobody has to signal it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::core::load::{Meter, RunLoad, Sample, Tallies};
use crate::core::model::JobId;
use crate::mac::clock::SystemClock;
use crate::mac::helper::Helper;
use crate::mac::load::MacLoad;
use crate::mac::sys;
use crate::ports::Clock;

/// The hidden subcommand that reads.
pub const VERB: &str = "read-load";
const ONCE: &str = "--once";

const EVERY: Duration = Duration::from_secs(1);
/// If one round takes longer, the process that reads is ended by macOS.
const STUCK_SECS: u32 = 10;
/// What is older than that says nothing about now.
const FRESH_MS: u64 = 5_000;
/// Before the next one after one that has not worked.
const PAUSE: Duration = Duration::from_secs(10);
/// No line is that long.
const LONGEST_LINE: u64 = 1_000;

/// Write a line every second until nobody reads them any more. With `once`,
/// write only one, about the next second.
pub fn read(once: bool) -> i32 {
    sys::end_after(STUCK_SECS);
    // This may go on for hours, and somebody else may be waiting for the end of
    // a pipe that is not meant for us.
    sys::close_what_was_handed_down();
    if !once {
        // As soon as whoever listens is gone, this ends.
        thread::spawn(|| {
            let _ = io::copy(&mut io::stdin(), &mut io::sink());
            std::process::exit(0);
        });
    }
    let Ok(reader) = MacLoad::new() else {
        return 1;
    };
    let mut meter = Meter::default();
    meter.next(&reader);
    let mut next = Instant::now();
    loop {
        next = after(next, Instant::now());
        thread::sleep(next.saturating_duration_since(Instant::now()));
        sys::end_after(STUCK_SECS);
        let Ok(line) = serde_json::to_string(&meter.next(&reader)) else {
            return 1;
        };
        let mut out = io::stdout().lock();
        if writeln!(out, "{line}").and_then(|()| out.flush()).is_err() || once {
            return 0;
        }
    }
}

/// When to look again after the look that was due at `due`. If that came far too
/// late, not at once: a few milliseconds say nothing, and could be all busy.
fn after(due: Instant, now: Instant) -> Instant {
    let next = due + EVERY;
    if next < now + EVERY / 2 {
        now + EVERY
    } else {
        next
    }
}

/// Whether the arguments after [`VERB`] ask for only one line.
pub fn is_once(args: &[String]) -> bool {
    args.iter().any(|arg| arg == ONCE)
}

/// What the next second is like, for somebody who does not want to go on
/// reading.
pub fn next_second(program: &Path) -> Option<Sample> {
    static CHILD: Helper = Helper::new();
    static TURN: Mutex<()> = Mutex::new(());
    let _turn = TURN.lock().unwrap_or_else(PoisonError::into_inner);
    let mut command = Command::new(program);
    command.args([VERB, ONCE]);
    let patience = Duration::from_secs(STUCK_SECS.into());
    let answer = CHILD.ask(command, patience).ok()?;
    serde_json::from_str(answer.text.lines().next()?).ok()
}

type Run = (JobId, u32);

struct Followed {
    since_ms: u64,
    tallies: Tallies,
    incomplete: bool,
}

#[derive(Default)]
struct Known {
    runs: BTreeMap<Run, Followed>,
    /// These were there before us.
    old: BTreeSet<Run>,
    /// The latest one, and when it came by both clocks.
    last: Option<(u64, i64, Sample)>,
}

/// The latest reading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Now {
    pub sample: Sample,
    pub at: i64,
}

/// Shared by the thread that listens and the one that answers questions.
#[derive(Default)]
pub struct Loads {
    known: Mutex<Known>,
    changed: Condvar,
}

impl Loads {
    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// These have been started before we were. How long they have been running
    /// is not known here.
    pub fn were_there(&self, runs: BTreeSet<Run>) {
        self.known().old = runs;
    }

    /// These runs are going on now. Returns what the machine was like during
    /// those that have ended.
    pub fn follow(&self, running: BTreeSet<Run>) -> Vec<(Run, RunLoad)> {
        let since_ms = SystemClock.elapsed_ms();
        let mut known = self.known();
        let mut ended = Vec::new();
        known.runs.retain(|run, followed| {
            let goes_on = running.contains(run);
            if !goes_on {
                let load = followed.tallies.sum_up(followed.incomplete);
                ended.extend(load.map(|load| (*run, load)));
            }
            goes_on
        });
        let was_idle = known.runs.is_empty();
        for run in running {
            let incomplete = known.old.contains(&run);
            known.runs.entry(run).or_insert_with(|| Followed {
                since_ms,
                tallies: Tallies::default(),
                incomplete,
            });
        }
        if was_idle && !known.runs.is_empty() {
            self.changed.notify_all();
        }
        ended
    }

    pub fn now(&self) -> Option<Now> {
        self.at(SystemClock.elapsed_ms())
    }

    fn at(&self, now_ms: u64) -> Option<Now> {
        let (came_ms, at, sample) = self.known().last?;
        (now_ms.saturating_sub(came_ms) < FRESH_MS).then_some(Now { sample, at })
    }

    /// Whether anybody still wants the next one.
    fn add(&self, sample: Sample, now_ms: u64, at: i64) -> bool {
        let mut known = self.known();
        if sample.ms > 0 {
            known.last = Some((now_ms, at, sample));
        }
        let began_ms = now_ms.saturating_sub(sample.ms);
        for followed in known.runs.values_mut() {
            // Only what lies within the run. The last bit of a second does not
            // matter.
            if began_ms + 100 >= followed.since_ms {
                followed.tallies.add(&sample);
            }
        }
        !known.runs.is_empty()
    }

    fn wait_for_work(&self) {
        let idle = |known: &mut Known| known.runs.is_empty();
        drop(self.changed.wait_while(self.known(), idle));
    }

    /// Have `program` read as long as anything runs, one at a time.
    pub fn keep_reading(&self, program: &Path) {
        loop {
            self.wait_for_work();
            let mut command = Command::new(program);
            command.arg(VERB);
            if self.listen(command).is_err() {
                thread::sleep(PAUSE);
            }
        }
    }

    /// Until nothing runs any more, or the program ends. It is gone afterwards.
    fn listen(&self, mut command: Command) -> io::Result<()> {
        let mut child = command
            .env_clear()
            // Nothing is ever written into it. It is closed when we are gone.
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let output = child.stdout.take();
        let result = output.map_or(Ok(()), |output| self.listen_to(output));
        // Both pipes are closed by now, and that is what it ends for.
        child.wait()?;
        result
    }

    fn listen_to(&self, output: impl Read) -> io::Result<()> {
        let mut output = BufReader::new(output);
        loop {
            let mut line = String::new();
            let read = output.by_ref().take(LONGEST_LINE).read_line(&mut line)?;
            if read == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let sample = serde_json::from_str(&line)?;
            if !self.add(sample, SystemClock.elapsed_ms(), SystemClock.wall_ms()) {
                return Ok(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::load::GpuBy;

    fn sample(cpu_pct: f64) -> Sample {
        Sample {
            ms: 1_000,
            cpu_pct: Some(cpu_pct),
            gpu_pct: Some(50.0),
            gpu_by: Some(GpuBy::Programs),
        }
    }

    fn shell(script: &str) -> Command {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[test]
    fn no_reading_is_about_a_few_milliseconds() {
        let ms = Duration::from_millis;
        let due = Instant::now();
        // As usual, and a little late: once a second on the whole.
        for late in [0, 5, 400, 500] {
            assert_eq!(after(due, due + ms(late)), due + ms(1_000), "{late}");
        }
        for late in [501, 990, 1_000, 1_005, 8_000] {
            assert_eq!(after(due, due + ms(late)), due + ms(late + 1_000), "{late}");
        }
    }

    #[test]
    fn a_reading_counts_for_a_few_seconds() {
        let loads = Loads::default();
        assert_eq!(loads.at(0), None);
        loads.add(sample(30.0), 10_000, 77);
        let now = Some(Now {
            sample: sample(30.0),
            at: 77,
        });
        assert_eq!((loads.at(10_000), loads.at(14_999)), (now, now));
        assert_eq!(loads.at(15_000), None);
        // One about nothing does not replace it.
        loads.add(Sample::default(), 11_000, 78);
        assert_eq!(loads.at(11_000), now);
    }

    #[test]
    fn a_run_gets_what_has_been_read_while_it_was_going() {
        let loads = Loads::default();
        let (first, second) = ((1, 1), (2, 1));
        loads.were_there([first, (9, 1)].into());
        assert!(loads.follow([first].into()).is_empty());
        let now_ms = SystemClock.elapsed_ms();
        // This one began before the job did.
        assert!(loads.add(sample(90.0), now_ms + 500, 0));
        assert!(loads.add(sample(10.0), now_ms + 1_500, 0));
        assert!(loads.follow([first, second].into()).is_empty());
        assert!(loads.add(sample(20.0), now_ms + 2_500, 0));
        let ended = loads.follow([second].into());
        assert_eq!(ended.len(), 1);
        let (run, load) = &ended[0];
        let cpu = load.cpu.as_ref().unwrap();
        assert_eq!((*run, load.incomplete), (first, true));
        assert_eq!((cpu.mean_pct, cpu.max_pct, cpu.secs), (15.0, 20.0, 2));
        let ended = loads.follow(BTreeSet::new());
        let (run, load) = &ended[0];
        assert_eq!((*run, load.incomplete), (second, false));
        assert!(!loads.add(sample(1.0), now_ms + 3_500, 0), "nobody is left");
        // Too short for anything.
        loads.follow([(3, 1)].into());
        assert!(loads.follow(BTreeSet::new()).is_empty());
        // But it is worth saying that nobody has looked at most of this one.
        loads.follow([(9, 1)].into());
        let ended = loads.follow(BTreeSet::new());
        assert!(ended[0].1.incomplete && ended[0].1.cpu.is_none());
    }

    #[test]
    fn whoever_reads_is_gone_before_the_next_one_comes() {
        let loads = Loads::default();
        let line = serde_json::to_string(&sample(5.0)).unwrap();
        // Nothing runs: after one line nobody listens any more, and it ends.
        let began = Instant::now();
        let forever = format!("while echo '{line}'; do /bin/sleep 0.1; done");
        assert!(loads.listen(shell(&forever)).is_ok());
        assert!(began.elapsed() < Duration::from_secs(5));
        assert!(loads.now().is_some());
        // Something runs, but the program does not do what it should.
        loads.follow([(1, 1)].into());
        for script in [
            format!("echo '{line}'"),
            "echo nonsense".into(),
            "exit 1".into(),
            "/usr/bin/yes | /usr/bin/tr -d '\\n'".into(),
        ] {
            assert!(loads.listen(shell(&script)).is_err(), "{script}");
        }
        assert!(loads.listen(Command::new("/no/such/program")).is_err());
    }
}
