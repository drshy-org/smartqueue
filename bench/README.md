# Numbers, and how to get them yourself

Everything here is measured on a normal, busy Mac, with jobs made for the tests,
except for [some real GPU jobs](#with-real-gpu-jobs). Nothing is estimated. Of the
test jobs `results/` has every single reading, not only the averages: of
[all experiments](#all-experiments), [with the GPU](#with-the-gpu), of
[three hours](#three-hours-of-small-jobs), and of two early trials.

The readings were taken in December 2026 with pre-release builds, and say so where
later ones name their commit. Paths are shortened in them.

## Run it

    cargo build --release --workspace
    cd experiments
    python3 exp1.py                              # about 13 minutes, 10 of them idle
    python3 exp2.py                              # half a minute
    python3 strangers.py                         # one minute
    python3 services.py                          # two minutes
    python3 wrong_ones.py                        # six minutes
    python3 exp3.py                              # six minutes
    python3 together.py                          # seven minutes
    python3 children.py                          # four minutes
    python3 restart.py                           # half a minute
    python3 recovery.py                          # up to 25 minutes, most of them idle; writes 500 MB
    python3 recovery.py disk requests logs       # seven minutes, on small disk images of its own
    python3 many.py                              # twelve minutes, 10 of them idle
    python3 outside.py                           # half a minute
    python3 priority.py                          # five minutes, compiles SQLite on two cores
    python3 readings.py                          # five minutes, takes up to 2 GB of memory
    python3 reaction.py                          # half an hour
    python3 acceptance.py                        # half an hour, takes up to 3 GB of memory
    python3 agents.py                            # a minute and a half
    python3 install.py                           # three minutes, most of them idle
    python3 upgrade.py --older FOLDER            # four minutes; FOLDER: `target/release` of an older commit
    python3 long.py                              # three hours of small jobs, with less than 1 GB of memory
    python3 day.py --older FOLDER                # the same with everything else that a day brings
    python3 two.py                               # two minutes

`children.py` and `exp3.py` leave out the jobs of programs that are not
installed. Each prints a summary and writes its readings to a file of its own,
by default in `~/Library/Caches/smartqueue-lab`. Commit first, then turn them
into one file, and look at it:

    bench/collect.py READINGS.jsonl... > bench/results/NAME.json
    bench/collect.py --table bench/results/NAME.json

The experiments register test services with `launchd` whose names begin with
`smartqueue.test.`, work in a new folder in `~/Library/Caches`, and remove both
at the end. They use well below 4 GB of memory and a low priority. Each ends by
going through every signal that was sent meanwhile, whoever has sent it: one
that went to a process that the experiment had not started, or to another job
than it was meant for, is a failure.

## What each experiment looks at

| | the question |
|---|---|
| `acceptance` | does everything work that somebody would rely on? 15 stories, from the order of the queue to a full disk |
| `agents` | does a program that asks over MCP hear the same as somebody at the command line, in every state of a job? |
| `children` | jobs with eight kinds of child processes are stopped 20 times each; is anything left? |
| `day` | like `long`, with shares, levels, `retry` and an update in between; is any job lost or run twice? |
| `exp1` | what does an idle scheduler cost, and how long do the most common steps take? |
| `exp2` | a job is stopped half way and runs again; is everything as before? |
| `exp3` | the scheduler and supervisors are ended at every moment; does a job break or run twice? |
| `install` | is everything as it was after installing and removing it, also if either is cut off? |
| `long` | the scheduler is ended 20 times in each of six moments; is any job lost? And does anything grow in three hours? |
| `many` | 30 000 old jobs, 900 waiting and 100 clients; does it stay small and quick? |
| `outside` | are the programs that a waiting job is told about really the biggest ones? |
| `priority` | do jobs get as much of the processor as what is started in a terminal? |
| `reaction` | memory runs out because a job grows; is the right one stopped, and in time? |
| `readings` | how well do the measured numbers fit what a program has really taken? |
| `recovery` | damaged ledger, full disk, a version that crashes or hangs, two schedulers at once |
| `restart` | what is left of the queue after a restart of the machine, which is made up? |
| `services`, `strangers`, `wrong_ones` | does anybody get a signal who should not, where that would be easy? |
| `together` | the same jobs one after the other, and handed over all at once |
| `two` | do jobs ever hold more shares than there are, and does every signal go to the very job? |
| `upgrade` | does any job notice when another version takes over? |

## With the GPU

All of the above only claims to use the GPU. `gpu/` has a program that does:
`gpu-task` fills 3 GB of the GPU's memory with numbers and computes with them
for 30 seconds, in pieces of a few milliseconds with longer pauses in between.
In the end it compares every number with what the processor has worked out.
`try.py` runs one of them, then two at once, then cancels one of two:

    python3 bench/gpu/try.py                     # about three minutes, takes 7 GB

`installed.py` does the same with the queue that is installed on this Mac, and
hands in a third job while two are running. It changes nothing about that queue,
and gives way as soon as another program needs the GPU:

    python3 bench/gpu/installed.py               # also about three minutes

The question is whether the queue sees the memory that the GPU has given to a
job, and how soon the machine has it back. It waits until the GPU is mostly free
and the memory is there, for half an hour at most, and says so if that never
happens. It needs `swiftc`, which comes with the Command Line Tools of Xcode.

`installed.py` has been run in two goes, 3 minutes and 24 seconds together.
Nothing else heavy ran meanwhile. The readings are in `results/gpu.json`:

| | |
|---|---|
| numbers that were wrong | none, in 8 jobs with 3 GB each |
| memory of a job | the GPU gave it 3072 MB, macOS counted 3191 to 3193 MB, and the queue was at most 1 MB off |
| two jobs | really ran at the same time |
| a third one | waited with "2 GPU jobs run already, and that is the limit", and began 0.1 s after the first had ended |
| a job that was cancelled | was asked once and had ended after 1.4 s; about one second of that is a pause that the program makes itself |
| what the machine had then | 3.2 GB more just after, 3.2 GB after 10 s, 3.3 GB after 30 s |
| the machine meanwhile | at least 26 GB to spare, no swap, no memory pressure |

**One check has failed**, with three of the eight jobs. A second after the
program had let go of its memory, macOS still counted 0.9 to 1.5 GB of it. The
rest came back when the program ended, right after that. So a program that stays
does not give the memory of the GPU back at once, and the queue goes on counting
it, as macOS does.

How much two jobs slow each other down is not measured here: the program rests
for more than three quarters of the time, and how far it came varied from 1700 to
3000 steps a second, whether one ran or two. So `slower` and `steps_per_s` in
these readings are of no use, and the third job is listed twice in them. The
script is corrected in both points. `try.py` itself has so far run with a
stand-in that takes ordinary memory.

## With real GPU jobs

Everything above uses jobs that were made for the tests. Real GPU jobs have gone
through a pre-release build as well, on a Mac with 64 GB and nothing else heavy
running:

| | one after another | at the same time | how often |
|---|---|---|---|
| two jobs, half of the GPU each | 49 s | 35 s | 5 |
| three other jobs, 30 of 100 each | 173 s | 70 s | once |

"One after another" is the time of each alone, added up. The output was the same.
Cancelling a job, ending the scheduler while one ran, and keeping room for a job that
takes the whole GPU worked as well, most of it tried only once. Two mistakes that
showed up have been corrected.

How much it saves depends on how much of the GPU one job leaves idle. So measure your
own; `gpu/try.py` is a job to begin with that everybody has.

## What is measured

| | how | how often |
|---|---|---|
| accepting a job | from starting `smartqueue submit` to its end; by then the job is safely on disk | 20 |
| stopping a job | from starting `smartqueue cancel` until `smartqueue wait` returns; by then all 4 processes are gone and that is on record | 20 |
| the same if it ignores the request | includes the 10 seconds it is given | 3 |
| an idle scheduler | CPU time and physical memory of the process, as macOS counts them | 10 minutes |
| while one job runs | the same | 30 seconds |
| a full sync of the disk | `F_FULLFSYNC` after a short line, 0.1 s apart, without smartqueue, for comparison | 100 |
| the scheduler is ended with SIGKILL | until launchd has started it again, and until it answers; launchd waits up to 10 seconds if it was younger than that | 10 + 10 |
| only the supervisor is ended | until a second run begins, after everything of the first is gone | 15 |
| the result cannot be stored | from the moment it can be stored again until it is | 5 |
| the same 12 jobs, one by one or handed over at once | when each one starts, and when all are done; they only hold memory and do not compute, on a pretended machine with a sixteenth of 64 GB | 3 |

Whether a job breaks or runs twice is not taken from the scheduler. Each
process of a job adds its number to a file five times a second. A gap, or two
runs whose marks overlap, would show there.

## All experiments

`results/all-experiments.json` has 30 runs with 6328 checks. Two of them failed, see
below. `children` has been run again since and is in `results/children.json`, with 175
checks, none failed. A few of the numbers:

| | |
|---|---|
| idle for half an hour | 28 ms of CPU time in all, 4.9 MB of memory |
| accepting a job | 10 ms, 13 ms at most |
| stopping a job with 4 processes | 0.03 s, 0.05 s at most |
| the same if it ignores the request | 10.2 s, 10 of them to let it end by itself |
| 160 jobs with eight kinds of child processes, stopped | nothing left of any |
| 30 000 old jobs, 950 waiting and 100 clients | 19 MB, 1.2 % of a core; 55 MB at most |
| a job grows by 50 or 100 MB a second | the right one was stopped 10 of 10 times, 10 in time |
| a job grows by 300 MB a second | the right one was stopped 10 of 10 times, **none in time** |
| signals sent | 4510, every one to a process of the experiments; see also [below](#three-hours-of-small-jobs) |

The jobs that grow run on a pretended machine with a sixteenth of 64 GB, so 300 MB
a second there are nearly 5 GB a second on the real one. That is too fast: when
the job was stopped, it had already taken more than there was.

The two runs that failed are in the file, next to the ones that passed later:

- `recovery`, logs: the experiment looked at a log that was still empty. The
  experiment was corrected, not the program.
- `readings`: when a job is stopped by force, its memory has to be back within
  10 %, measured on the whole machine. That was 1816 of 2048 MB, while other
  programs took and gave several GB within the same seconds. Repeated without a
  change when the machine was quieter, it was 2061 MB.

One run is missing: `recovery.py slow`, where memory runs out while the ledger
cannot be written for 30 seconds. It has passed, but git could not be read at
that moment, so its readings do not say which commit they are of. Experiments now
refuse to begin then.

## Three hours of small jobs

`day`, on a pretended machine with a sixteenth of 64 GB:
2783 jobs in three hours, while the scheduler was ended with SIGKILL 78 times. The
readings are in `results/three-hours.json`. To repeat it, build another version in
another folder, for the update at the end:

    git worktree add ../older VERSION
    (cd ../older && cargo build --release --workspace)
    python3 experiments/day.py --older ../older/target/release

| | |
|---|---|
| jobs that ended as they should | 2783 of 2783: none lost, none run twice that should not have |
| the scheduler was ended while a job | was handed in 20 times, waited 66 times, was let in 20 times, ran 78 times, was stopped 20 times, had its result written 29 times; often several at once |
| run again with `retry` | 109, each once more and from beginning to end |
| got another level | 723 |
| stopped because memory ran out, and run again later | 17 |
| to the version before and back, while jobs ran and waited | all jobs known to both, none went back |
| memory of the scheduler | 8.8 MB early, 8.4 MB late, 18 MB at most, just after a start |
| output that is kept | 104 MB at most; the limit was 100 MB, and old output is only deleted now and then |
| on the disk for each job | 1.2 KB in the ledger, 25 KB in small files, until it is deleted after 30 days |

How it is known: each job writes a number to a file of its own five times a
second. The experiment, not the scheduler, compares that with what the job should
have done, once when it has ended and once more at the end.

**Two of the 3316 checks failed.** Both were looked into with an experiment of its
own, `two`, which passed (`results/two.json`):

- *Never more shares in use than there are.* In the ledger two jobs that each take
  all 100 overlapped by 9 ms. The ledger writes down the end of a job a moment
  after its last process has gone, and by then the next one may have begun. In
  `two`, 400 such jobs write down their beginning and end themselves. By their own
  clocks none overlapped. The ledger had no overlaps either in the run that is kept
  here, and up to four of 1 ms in three others. `day` now only counts what is longer
  than 100 ms, and still writes down what the ledger says.
- *Every signal went to a process of ours.* Of 1708 signals, the record of one
  does not prove where its target came from. It was a `sleep` of a job that had
  just been cancelled. The supervisor of that job was told to stop, and 2 ms later
  it asked the shell of the job to end. 18 ms after that the scheduler asked the
  `sleep`, because the supervisor was gone by then. Once a process has ended,
  macOS may name launchd as the creator of its children, and that is all that this
  record has. The experiment had not seen the `sleep` before either: it lived for
  less than half a second. So nothing outside of the program shows whose it was.
  The program had its own reason: [it only signals what is on its
  list](../docs/how-it-decides.md#what-it-stops-and-what-it-never-touches), and
  nothing gets there unless its creator was seen and is proven, too. When that was
  seen for this one, that build has not written down. Now it is written down with
  every signal, and a test in `tests/stopping.rs` has a job whose command ends
  first and whose child is stopped later. In `two`, 150 jobs that start one short
  child after the other are cancelled, and they write down the number of each
  child: every child that got a signal was one of that very job.

The script has changed since in how it counts shares, as said above, and not in what
it does to the jobs. The Mac was in normal use meanwhile.

## What waiting together saves

Twelve test jobs that ask for 3, 8 or 20 GB of 64 and hold them for 5 to 15
seconds. `waiting-together.json` is from an early version. The same was measured
again later, with the same result, and is in `all-experiments.json`.

| | all done after | a job waited, median | longest |
|---|---|---|---|
| one after the other | 100 s | 53 s | 95 s |
| handed to the queue at once | 30 s | 5 s | 15 s |

This is the time that is saved on waiting for memory. Jobs that share the
processor or the GPU slow each other down, and that is not in these numbers. At
most 5 ran at a time.

## What the tests found, and what was fixed

A result only counts if every check of that version has passed. These have
failed before, and the whole round was repeated after each fix:

- Of 30 jobs that were just starting while the scheduler was ended, 24 ran a
  second time after the first run was over, never beside it. Most likely the
  experiment itself had asked for that, but its records could not prove it. It
  now writes down each request and its answer, and what it expects is stricter.
- A process that hid its environment, its session and its lock was not found,
  so a second run could have started beside it. It is found now, by the group
  that macOS keeps it in.
- A service that a job had brought up could have been stopped with it, if macOS
  no longer remembered which process had started it. This was found by reading
  the code, not by an experiment. There are tests for it now.
- Writing a new version over the program with `cp` ended everything that ran it:
  macOS kills programs whose file changes. The scheduler now has a copy of its
  own.
- An update that was cut off, followed by one that failed, lost the version that
  had worked.
- `wait` gave up when the scheduler was exchanged. It goes on with the next one.
- An old copy of the ledger was not noticed if jobs had only waited since then.
- A queue could stand still for a job that only waited for its turn, although
  nothing was in its way.
- Once only the program itself was built again, and not the copy of it that
  pretends to be another machine. For an hour half of the experiments tested the
  version before. They now refuse to begin if any program is older than its
  source.
- The experiment about the size of logs has failed three times for reasons of
  its own. Twice it took the 64 MB that the scheduler sets aside for a part of
  the log, and once it looked at a log that was still empty.
- When git could not be read, the readings said that the code had no changes.
  Experiments now refuse to begin then.
- One experiment had a wrong setting, ended after a second, and counted as
  passed. An experiment without a single check now counts as failed.
- A test counted every process on the machine whose command line had a certain
  text in it. It failed once, because the shell that ran the test had that text
  in its command as well. Tests now use numbers that nobody else has.
- A job that grew by 5 GB a second was stopped, and it was the right one, but by
  then it had taken more than there was. The experiment had only asked whether
  the right one was stopped. It now also asks whether memory was left, and
  [the page about the tests](../docs/testing.md#what-to-know-when-you-submit-jobs)
  says how fast is too fast.

## Known limits of the version in `first-core.json`

- If the disk is completely full and the scheduler is ended as well, it cannot
  start again until there is room. In 2 of the 5 rounds it was, so it answered
  only in the other 3. No result was lost.
- A process of which nobody saw where it came from is found and named, but
  never stopped. In the test that is made for this, that was so for all 9 of
  them. Of 30 processes that were left behind in ordinary ways, all were
  stopped.
- These numbers are of an early version without memory limits or a queue.
