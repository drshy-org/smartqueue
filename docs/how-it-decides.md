# Who starts, who is stopped, and what is never touched

[Back to the overview](../README.md)

## How it fits together

One binary, three roles:

| Role | Lives | Does |
| --- | --- | --- |
| `daemon` | always, started by launchd | the only process that decides and writes the ledger |
| `run-attempt` | one per run | holds the job's lock, starts the command, saves how it ended |
| everything else | while you use it | passes your request to the daemon |

Killing the daemon does not touch running jobs: every supervisor lives in its
own session. When the daemon comes back it first compares the ledger with what
is really running, and only then starts anything new.

## Who starts, and when

A job starts if its memory is there: what macOS could give away right now, less
a reserve of 15 %, less what the running jobs have asked for and do not use yet.
What other programs use is counted, too, because it is measured and not
assumed. A job that does not fit waits and says how much is missing.

Besides memory a job can take a share of anything that is limited. The GPU is
always one of these: there is 100 of it, and a job that uses it and says nothing
takes 50, so two of them run at a time. Jobs that say `--share gpu=30` run three
at a time. You can add shares of your own, such as two licenses. See
[shares](guide.md#jobs-at-the-same-time-shares).

Smaller jobs may start before a big one that does not fit. After 15 minutes, or
when five have passed it, what it needs is kept free, first its shares and then
its memory: from then on others only start if they do not make it wait longer.
That holds for those behind it. Jobs of a higher level still go first.

Who comes first is decided by two rules, `order = ["level", "turns"]`: the
higher level first, and among equals each folder in turn, so that a hundred
jobs from one place do not hold up a single one from another.

GPU jobs have limits of their own. However small their shares are, no more than
four run at a time, and their memory together has a limit as well. If the
machine restarts unexpectedly while they run, there is one at a time for a day.
If it does so twice within a day, none starts until you run
`smartqueue gpu-resume`.

## When memory runs out

Once a second it looks at the memory that is left, at the pressure that macOS
reports, at pages that have to be brought back and at swap. If several of them
are bad for five seconds, one job is stopped: the lowest level first, then
whoever uses much more than it has asked for, then the one that started last. A
job that grows by more than about 2 GB a second can use up the last 15 % of 64
GB within these five seconds, so let it ask for what it needs at its peak. The
one that is stopped gets ten seconds to clean up. If macOS itself calls the
shortage critical, nobody waits to be sure, and it gets three. Then the machine
gets ten seconds to recover before the next one is considered. The job runs
again by itself once the machine has been calm for 30 seconds, and asks for more
if it has needed more.

Jobs that may not be stopped never are, and jobs that use the GPU are not
either, unless you allow it (`gpu_auto_stop`). If nobody is left to stop, there
is a warning.

`--stop-above SIZE` sets a limit for a single job, also for one on the GPU. It
is stopped as soon as it uses more, whether there is room or not. This is
checked once a second, so it is a safety net and not a hard limit. It is asked
to end and not killed, unless memory runs out as well.

## What it stops, and what it never touches

The rule is: don't, unless it is proven. A process is only stopped if it came
out of the job, and that has been seen: who started it, who started that one,
and so on up to the supervisor of the job. Everything else that points to the
job, such as an inherited environment or the same session, only shows that
something may still be there. It is never a reason to stop it.

One function sends all signals, `send` in `src/mac/signal.rs`, and
`scripts/check_signals.py` fails if there is any other way. In the program two
places call it:

| who | where | when |
|---|---|---|
| the supervisor of a job | `Supervisor::signal` in `src/runner.rs` | the job is cancelled, or stopped because memory runs out |
| the scheduler | `MacProcesses::signal` in `src/mac/proc.rs` | to tell a supervisor that its job has to stop; to stop the job itself if the supervisor is gone or late, also after the scheduler has crashed; to stop what a job has left behind |

`setup` and `uninstall` send none: they ask launchd to end the scheduler, by its
name. `uninstall` refuses as long as a job runs or waits.

`send` refuses unless every one of these is still true at that moment:

- the process is on the list of those that are proven, with the same number
  *and* the same unique id, which macOS never uses twice;
- it was started after the job, and the machine has not restarted since;
- macOS itself keeps the process in the group of our scheduler;
- it belongs to the same user.

A process may end right after that, and another one may get its number. So the
kernel is not only told the number but also the version that macOS counts for each
process. It compares both while it delivers the signal. If they do not fit, it
delivers nothing, and everything is checked again.

Every attempt is written to `logs/signals.jsonl`, also those that were refused,
and why. `came_from` there is the proof: the unique ids of all through whom the
process has come out of the job, the supervisor first, as macOS has named them when
that was seen. It is empty for the supervisor itself. `parent` is what macOS says
when the signal goes out, and that may be 1, launchd, once the creator has ended.

Some processes are left alone although they did come out of the job, because
others may depend on them by now: whatever is connected to a terminal or keeps
one open, services that the job was the first to need and that have detached
themselves, and all that these have started.

| | stopped | when the command has ended |
|---|---|---|
| came out of the job, and that was seen | yes | gets 10 seconds to end by itself, then it is stopped |
| the same, but the job uses the GPU or must not be stopped | only if you cancel it, or have allowed it (`--stop-above`, `gpu_auto_stop`) | named, with a warning |
| looks like it, but nobody saw where it came from | no | named, with a warning |
| came out of the job, but others may use it | no | named, with a warning |
| one of the jobs has started it, but nobody saw which one | no | named, with a warning; keeps a share of the GPU for a minute at most |
| a service of macOS that came up because a job needed it | no | |
| started by a service that was there before, or by `open` | no | |

A job ends when its command ends, and that exit code counts. If it has left
something behind, that is given ten seconds and then stopped as the table says,
and only then does `wait` return, after little more than a minute at most.

A service of macOS that comes up when a program asks for it, for example while it
uses the GPU, is not something that a job has left behind: it ends with the program
that needs it. What counts as one is not a matter of names.
launchd must have started it, it must be a program that only launchd can start,
and that program must be on the read-only volume of macOS itself. If any of that
cannot be read, it counts like everything else.

If nobody saw which job has started something, it may still show whose it is:
only one job was there by then, or it writes to the output of one of them or
holds its lock. Then it counts for that job alone, and if not, for every job
that it may have come from.

Something that stays is named by `status`, with the reason why it is not
stopped, for as long as it stays. But the job is never run a second time while
something of the first run may still be there, not even with `retry`.

If you cancel a job that runs, or it is stopped, it counts as `stopping` until
everything that may be a part of it is gone.

## What it asks macOS that Apple does not document

Some answers that this needs are only given by interfaces that Apple does not
describe, or says may change. They work on macOS 27.2. If a later macOS does not
answer any more, or not in the way that is expected, this happens:

| what is asked | what for | without an answer |
|---|---|---|
| the unique number of a process and of the one that has created it (`proc_pidinfo`, flavour 17) | to know which processes belong to a job, and that a number has not been given to another process since | no job starts, and no signal is sent |
| the group that launchd has started a process in (`proc_pidinfo`, flavour 20) | the proof that the scheduler has started it | no signal is sent, not even if you cancel the job |
| how short of memory macOS is, and how many pages are free (`sysctl`: `kern.memorystatus_vm_pressure_level` and some below `vm.`) | to decide what starts, and what is stopped if memory runs out | nothing starts and nothing is stopped, and `status` says why |
| how long each program has used the GPU (`AppUsage` of `IOAccelerator`) | only shown | the load that the driver reports is shown, and without that none |
| which app a process belongs to (`responsibility_get_pid_responsible_for_pid`) | only shown, where a job that waits is told who uses the memory | the name of the process itself |

So what cannot be read never makes it stop something. It also reads what `top`
prints, for the names of the programs that use the memory. A line that it does not
understand is left out there.
