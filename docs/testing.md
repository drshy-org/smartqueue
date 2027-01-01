# How it is tested

[Back to the overview](../README.md)

In two ways:

- About 700 automatic tests, many of them against a pretended Mac on which
  every step can be cut off. One of them plays through hours in which everything
  goes wrong, and looks at every single decision.
- Twenty-two experiments with real processes on a normal, busy Mac, in
  [`experiments/`](../experiments). Where they need a Mac that runs out of memory
  or restarts, only its readings are made up. Jobs, files and signals are real.

Among other things they end the scheduler with SIGKILL 20 times while jobs are
handed in, started, running and stopped, and the supervisor of a job 20 times.
They overwrite pages of the ledger, fill up small disks at every step of a job,
let memory run out 20 times next to a larger program that is not ours, stop jobs
with child processes of eight kinds, and update from one version to the next
while jobs run. With a pre-release build one handed in 2,783 small jobs in three
hours and ended the scheduler 78 times. Whether a job breaks or runs twice is not
taken from the scheduler: the jobs leave marks themselves. And each experiment
ends by going through every signal that was sent. One that went to anybody else
would be a failure. None has been found. In the three hours, the record of one of
1,708 signals does not prove where its target came from:
[what was looked into](../bench/README.md#three-hours-of-small-jobs).

`bench/` has [the numbers](../bench/README.md) and how to repeat them.

## What the tests cover

They have run on one Mac with Apple silicon, 64 GB and macOS 27.2, in December 2026.
The automatic tests have passed on GitHub's Macs as well, with macOS 15 and 7 GB of
memory, in three full runs, without the four that need a real GPU or read how busy the
machine is. Not covered yet:

- everyday work over a longer time. Real GPU jobs have run for about a quarter of an
  hour, alone and together, see [the numbers](../bench/README.md#with-real-gpu-jobs);
- jobs at the same time that each need all of the GPU;
- a real restart or a power cut in the middle of work. Both are simulated, with a
  made-up restart and with everything ended at once;
- memory that really runs out. The pressure is simulated;
- jobs that run in `tmux`, in containers or inside another app;
- the experiments on other Macs and other versions of macOS. Besides the automatic
  tests only this has been tried there, on rented Macs with macOS 26 and 15 that had
  never seen it: installing it with Homebrew and with the one command, `setup`, two
  small jobs, the tools over MCP, and removing it without a trace. The copy for
  macOS 15 came from the other Mac. macOS 14 has not been tried;
- a copy that a browser has downloaded. The program is not signed by an Apple
  developer, and macOS refuses it then. `curl` and Homebrew do not mark what they
  download as coming from the internet, so that runs;
- more than one user at a time.

## What to know when you submit jobs

- **Ask for the peak.** It takes about five seconds to be sure that memory runs
  out, and to stop a job. On a Mac with 64 GB, a job that grows by more than about
  2 GB a second can use up the last 15 % in that time. On a smaller Mac, slower
  growth is enough.
- **Say `--gpu yes` if a job uses the GPU.** What a job says is what counts: it is
  not checked.
- **Give jobs a share of whatever else is scarce.** Memory and shares are planned,
  processors are not. Two jobs that need all processors start at the same time if
  there is memory for both, unless you give them a share of something for that.
- **Levels are strict.** As long as jobs of a higher level keep coming, a lower
  one waits.
- **Folders that macOS protects,** such as Documents, Desktop or Downloads: macOS
  may ask, in the name of smartqueue, and the job waits or fails until you answer.
- How busy the processors and the GPU are is shown for the whole Mac, for your
  information. It does not decide what starts.
- A process that cannot be proven to belong to a job is named and never stopped.
  That is on purpose.
- It looks after one Mac, and starts jobs as soon as they fit: there are no fixed
  times, and no jobs that wait for the result of another one.
