# Using smartqueue

- [The first job](#the-first-job)
- [The three facts](#the-three-facts)
- [Waiting, and what the exit code says](#waiting-and-what-the-exit-code-says)
- [Looking at what goes on](#looking-at-what-goes-on)
- [Running it again](#running-it-again)
- [Jobs that belong together](#jobs-that-belong-together)
- [Jobs at the same time: shares](#jobs-at-the-same-time-shares)
- [Jobs on the GPU](#jobs-on-the-gpu)
- [What earlier runs tell](#what-earlier-runs-tell)
- [Programs that speak MCP](#programs-that-speak-mcp)
- [Settings](#settings)
- [Warnings](#warnings)
- [When something breaks](#when-something-breaks)
- [What is on the disk](#what-is-on-the-disk)
- [For scripts and programs](#for-scripts-and-programs)

## The first job

    $ smartqueue submit --mem 1 --can-stop yes --gpu no -- /bin/sh -c 'sleep 3; echo done'
    job 2: queued (waiting to start)
      has waited for 0 s
      command: /bin/sh -c 'sleep 3; echo done'

    $ smartqueue wait 2
    job 2: succeeded (finished)
      ran for 3 s
      command: /bin/sh -c 'sleep 3; echo done'
    output: /Users/me/.smartqueue/jobs/2/attempt-1.log
      done

It is job 2, because `setup` has run number 1 to see that everything works.

`submit` returns as soon as the job is safely on disk. The window that you
submitted it from can be closed, and the job goes on. It gets the environment
and the folder that you submit it from.

What follows `--` is a program and its arguments. There is no shell in between,
so for pipes, `&&` or `*` name one: `-- /bin/zsh -c 'make && ./test *.txt'`.

## The three facts

They have no default, because only whoever submits the job can know them.

**`--mem`: the most memory it will use at any time**, with all its children and
with what it uses on the GPU. 6 means 6 GB of 1024 MB each; `"500 MB"` works
too. If you do not know, guess high the first time: `status` says how much it
uses now, and `status --json` of a finished job has the most it has used
(`peak_gb`). More than the memory of the machine less the reserve is refused,
which leaves 54 of 64 GB. Too much means that others wait for nothing. Too
little means that it is among the first to be stopped if memory runs out.

**`--can-stop`: whether it may be stopped half-way and run again from the
start.** Say `yes` if running it twice does no harm: it writes its result at the
end, or over the old one. Say `no` if it sends something, pays for something, or
adds to a file. A job with `no` is never stopped to save memory and never run
again by itself, not even after a crash of the machine.

**`--gpu`: whether it computes on the GPU**, as programs with MLX, PyTorch or
Metal do. Such jobs have limits of their own and are not ended by force, because
that can bring down the whole machine.

And if you like:

| | |
|---|---|
| `--share NAME=N` | how much it takes of something limited, such as `gpu=30`, see [shares](#jobs-at-the-same-time-shares) |
| `--kind NAME` | a word for jobs that do the same work, to [compare their runs](#what-earlier-runs-tell); it changes nothing else |
| `--level urgent\|high\|normal\|low` | who goes first; also for a job that waits: `smartqueue level 7 high` |
| `--stop-above SIZE` | stop it as soon as it uses more, and do not run it again. Not below `--mem`, and not with `--can-stop no` |
| `--remind-after 2h` | show a warning if it runs longer |
| `--request-id ID` | submitting the same id twice runs the job once |
| `--env KEY=VALUE` | add to or change its environment |
| `--cwd DIR` | run it in another folder |
| `--by NAME` | who is asking; jobs of different names take turns. Without it that is the folder |

## Waiting, and what the exit code says

`wait` ends when the job does, shows its last lines, and has the exit code of
the job, or one of these. However long the job takes, it goes on for as long as
there is a scheduler that reacts. If that goes away meanwhile, or stands still,
`wait` goes on for about three minutes, asks again, and asks the next one if there
is one by then. With `--timeout` it notices a scheduler that stands still only when
the time is over.

| code | |
|---|---|
| 128 + n | the command was ended by signal n |
| 120 | cancelled |
| 121 | given up: it needs more than there is, or more than its own limit, or it was stopped three times |
| 122 | interrupted, for example by a crash of the machine, and not run again |
| 123 | nobody knows: the scheduler gave no answer, there is no such job, or the command line of `wait` makes no sense |
| 124 | not finished: only with `--timeout` |
| 125 | the command could not be started |

All other commands end with 0, 1 if it was refused or could not be confirmed in
time, 2 if the command line makes no sense, and 123 if the scheduler gives no
answer.

If you interrupt `wait`, the job goes on. To end the job, use `cancel`. A job
that is asked to end gets SIGTERM and ten seconds (`stop_grace`), and is ended
by force after that. A job on the GPU is not, unless you say `cancel --force`.

## Looking at what goes on

    $ smartqueue list
    job 1: running
      has run for 1 s, uses 3 MB of 6.0 GB
      command: ./build.sh
    job 4: running, high
      has run for 1 s, uses 3 MB of 2.0 GB
      command: ./test.sh
    job 2: queued (waiting to start: 3.1 GB of memory are missing)
      has waited for 1 s
      command: ./train.sh one
    job 3: queued (waiting to start: 3.1 GB of memory are missing)
      1 before it in line, has waited for 1 s
      command: ./train.sh two
    job 2 has waited longest, for 1 s, and 1 that came later have started before it
    order: level, then turns

    $ smartqueue machine
    memory: 44.5 GB of 64.0 GB available, 9.6 GB stay free, danger: none
    GPU: 1 of 4 jobs (that is the usual limit), using 0.0 GB of 41.5 GB
    busy: CPU about 18%, GPU about 56% (the whole machine)
    share gpu: 50 of 100 taken (job 1)
    disk: 96.6 GB free
    order: level, then turns

How busy the processors and the GPU are is about the whole machine, with all
programs that run on it, and not exact. It is only shown and decides nothing.
While a job runs it is read once a second, and `status` of a finished job has
the average and the most. If no job runs, `machine` takes a second to look.

`status JOB` says for a waiting job which other programs take the most memory.
`logs JOB` says where the output is and shows the last lines; the file grows
while the job runs, so `tail -f` works.

A job is in one of these states:

| | |
|---|---|
| `queued` | waits for its first run |
| `running` | |
| `stopping` | was asked to end and has not, or something of it is still there |
| `requeued` | was stopped or interrupted, and runs again by itself |
| `succeeded` | the command has ended with 0 |
| `failed` | it has ended with something else, or could not be started |
| `cancelled` | somebody has cancelled it |
| `gave_up` | it needs more memory than it can have, or was stopped three times |
| `interrupted` | it was cut off, and may not be run again by itself |

## Running it again

`retry JOB` runs a job once more that did not succeed. It keeps its number, and
every run has a log of its own: `logs JOB 1`. `--mem` corrects what it asks for.

It does not start while something of the run before is still there. If you react
to a failure in a script, add `--seen RUN` with the run that you have seen fail:
if there has been a later one, nothing is started.

By itself a job only runs again if it has `--can-stop yes`, and if it was
stopped to save memory or cut off. After the third time it does not, and a GPU
job never does if the machine went down unexpectedly while it ran. No job runs
again because its command has failed.

## Jobs that belong together

There are no dependencies. If a job needs the result of another, wait:

    first=$(smartqueue submit --json --mem 20 --can-stop yes --gpu no -- ./build | plutil -extract job raw -)
    smartqueue wait "$first" && smartqueue submit --mem 4 --can-stop yes --gpu no -- ./test

Or put both into one script and submit that. Every command inside of a job has
`SMARTQUEUE_JOB` in its environment. A script that submits its heavy parts
itself should look whether that is set, and run them directly in that case. A
job must not wait for another one, because it would hold memory that the other
needs, so `wait` refuses that at once.

    if [ -n "$SMARTQUEUE_JOB" ]; then
        ./build "$@"
    else
        smartqueue submit --mem 6 --can-stop yes --gpu no -- ./build "$@"
    fi

## Jobs at the same time: shares

Memory is not the only thing that jobs compete for. For everything else a job
can say which share it takes, and jobs run at the same time as long as their
shares fit:

    smartqueue submit --mem 6 --can-stop yes --gpu yes --share gpu=30 -- ./train one

**`gpu` is always there**, 100 of it. A job with `--gpu yes` that says nothing
takes 50, so two of them run at a time. If you know that yours leave much of the
GPU idle, say 30 or 25 and more of them run. If one is slowed down by any other,
say 100. A job with `--gpu no` can take a share as well, for example tests
that open windows.

**Shares of your own** are for whatever only so many jobs can use at once: a
license, a device, a server. Up to eight go into the settings, and a job that
does not name one takes nothing of it:

    [shares]
    license = 2

A share is what the job says. Nothing measures it, and nothing slows a job down
that takes more. A job that has to wait says for what:

    job 3: queued (waiting to start: the GPU share is not enough: it takes 40, and 80 of 100 are taken (jobs 1, 2))

A job gives its shares back when it has ended. If something of it is still
running after that, it keeps its share of the GPU until that is gone, and
`machine` says which job it is. If nothing shows which job that has come from,
the share is free again after a minute. `retry` can change shares:
`--share gpu=100`, or `--share license=0` to run the job without one.

If you take a share out of `[shares]`, or leave less of it than a waiting job
asks for, that job is given up as soon as you run `smartqueue reload`, because it
could never start. Once the share is back, `retry` puts the job in line again.

When a job has waited for 15 minutes (`big_job_wait`), or five have passed it
that use something it lacks (`big_job_passes`), what it needs is kept free for
it until it starts: first its shares, and once those are there, its memory. That
holds for those behind it, and only as far as they would make it wait longer.

## Jobs on the GPU

Up to four run at a time, if their shares allow it. Their memory together stays
below 80 % of what macOS lets the GPU use. Both can be changed (`gpu_slots`,
`gpu_mem_limit`). With more than four at a time, or more than 90 % of the
memory, some machines have restarted by themselves, so `reload` warns of that.

They are not stopped when memory runs out, unless you allow it with
`gpu_auto_stop`. If the machine restarts unexpectedly while GPU jobs run, there
is one at a time for a day. If it does so twice within a day, none starts until
you run `smartqueue gpu-resume`. From then on there is one less at a time than
there were when it happened, until macOS is updated. If it was no crash, but for
example only the power, `gpu-resume --reset` forgets all of it. If you have set
`gpu_slots` to a number, that number counts again after the first day.

Most of this has been tested with jobs that only say that they use the GPU.

## What earlier runs tell

Give jobs that do the same work the same `--kind`. Once such a job has finished,
`status` and `wait` say what the earlier ones have shown, and `machine` does for
the kinds that were used last:

    memory: it asks for 30.0 GB, but the last 10 successful runs of this kind used at most 12.0 GB; 14 GB would be about right
    two at once: it looks as if nothing gets done sooner that way: 60 s alone (6 runs), 126 s with another one of this kind (8 runs); the amount of work may differ, too; `--share gpu=100` keeps them apart

The first needs three successful runs. It comes if the job asks for less than
was used, or for far too much. A run during which the scheduler was started
again does not count for it, because it may have used more than was seen; if it
is known to have used more than all the others, nothing is said. The second needs
five that were alone and five that ran next to exactly one other of their kind,
all with the present macOS. Runs next to anything else do not count. It is only
said, never acted on.

## Programs that speak MCP

`smartqueue mcp` offers eight tools over the Model Context Protocol: `submit`,
`status`, `list`, `wait`, `cancel`, `retry`, `logs` and `machine`. They say
exactly what the command line says with `--json`. This is for programs that can
use such tools, for example coding agents. If you have none, skip this section:
nothing else depends on it.

smartqueue does not look for such programs, and neither reads nor changes their
settings. You add the entry yourself. This is what goes into it:

| | |
|---|---|
| kind | a local server over standard input and output, often called `stdio` |
| command | `/Users/me/.smartqueue/smartqueue`; `echo ~/.smartqueue/smartqueue` prints yours |
| arguments | only one: `mcp` |
| environment | nothing, unless you have chosen another folder: then `SMARTQUEUE_HOME` with that |

Where it goes is said in the documentation of the other program. Many keep such
entries in a file like this:

```json
{
  "mcpServers": {
    "smartqueue": {
      "command": "/Users/me/.smartqueue/smartqueue",
      "args": ["mcp"]
    }
  }
}
```

That is the copy of the program that `setup` has made. It stays where it is when
you update. `uninstall` takes it away and does not know of your entry, so remove
that as well.

**Know what you allow.** Jobs run with your rights and outside of any sandbox. A
program that may submit jobs can therefore run any command, even if it is locked
in otherwise.

Jobs that it submits get the environment that it has started `smartqueue mcp`
with. That may be less than your shell has, so commands are best named by their
full path.

A program in a sandbox may find that the command line cannot reach the
scheduler. It then says `blocked`, not that the scheduler is down. The tools
usually work there, because they are started from outside.

Some programs give up on a tool after a while. `wait` answers after 50 seconds
unless it is asked for more, up to ten minutes, and can be called again.

The tools explain themselves. If a coding agent still runs heavy commands
directly, a line like this in the file with its instructions helps:

> Run whatever takes gigabytes of memory, computes on the GPU or runs for long
> with the tools of smartqueue. Submit it once, then `wait` until `finished`.

## Settings

`~/.smartqueue/config.toml` lists every setting with its default and what it
does. A change counts after `smartqueue reload`, which refuses the whole file if
any line is wrong. Until then the old ones stay in use, also after a restart.

    smartqueue settings

shows every setting as it counts now, and whether that is the default or comes
from the file. The scheduler says so itself. If it does not run, or does not
answer, the values are read from the files, and the first line says that. A line
in the file that begins with `#` never counts.

Those that you may want to change first:

| | default | |
|---|---|---|
| `reserve` | `"15%"` | stays free for everything else when a job is started |
| `danger_line` | `"15%"` | with less than this and one more sign of trouble a job is stopped |
| `order` | `["level", "turns"]` | who goes first |
| `big_job_wait` | `"15m"` | after that what it needs is kept free for a job |
| `gpu_slots` | `"auto"` | how many GPU jobs run at a time, however small their shares are |
| `gpu_share_default` | `50` | what a GPU job takes that does not say it |
| `[shares]` | `gpu = 100` | how much there is of each |
| `disk_min` | `"auto"` | with less than this on the disk nothing starts: 40 GB, or a tenth of a small disk |
| `log_max`, `log_total` | `"50 MB"`, `"5 GB"` | how long the log of one run can get, and all of them together |
| `log_keep` | `"24h"` | so long after the end of a job its logs are deleted, but not what is known about it |
| `keep_days` | `30` | then a job is deleted with everything that is known about it |
| `max_unfinished` | `1_000` | with so many waiting or running no more are accepted |

Jobs of a folder can count one level higher or lower:

    [folder_level]
    "/Users/me/website" = "raise"

## Warnings

They are a part of what `machine`, `list` and `status` say, for as long as they
hold. Nothing is sent to anybody. On the command line they are sentences. These
names are the `kind` in what `--json` and the tools of `mcp` say.

| | |
|---|---|
| `nobody_to_stop` | memory runs out, and no running job may be stopped |
| `left_behind` | something that a job has started is still running, and is not stopped |
| `stuck` | a job was asked to end more than a minute ago and is still there |
| `unsettled` | it cannot be found out what has become of a run, so it is not run again |
| `fault` | the records of a job contradict each other, or its memory cannot be measured |
| `remind`, `long_run` | a job runs longer than you have said, or than 12 hours |
| `disk_low` | less than `disk_min` is free |
| `ledger` | the ledger cannot be written, so nothing starts |
| `ledger_rebuilt` | it was damaged or gone, and has been put together again within the last day |
| `scheduler_crashes`, `scheduler_fault` | the scheduler itself has trouble |
| `cannot_start`, `no_processes`, `memory_unreadable` | macOS refuses something that every job needs |
| `config` | the settings in use are damaged; it says so if nothing starts until `reload` has succeeded |
| `gpu_held` | the machine has restarted twice during GPU jobs: look into it, then `gpu-resume` |
| `gpu_over_limit`, `gpu_leak`, `gpu_limit_unknown` | GPU jobs use too much, have not given everything back, or nobody knows how much there is |

## When something breaks

Every decision is written to the ledger before it is carried out, so after a
crash the scheduler compares the ledger with what is really running and goes on
from there. Jobs do not notice that it was gone.

**The ledger is damaged or gone, or has lost its latest changes.** It is put
aside, never deleted, and a new one is made from the folders of the jobs. What
still runs is followed to its end. What has left a result keeps it. Nobody can
say about the others whether they have run, so they become `interrupted` and
only run again if you say so. There is a warning for a day. A ledger of a newer
version is not touched at all, and nothing starts until that version is back.

**The scheduler itself crashes again and again.** If it happens while jobs are
being started, it starts one at a time until it is clear which one it is. A job
that has brought it down three times fails. If different jobs do, the fault is
its own: then it only tries one every ten minutes, each in turn, and goes on as
soon as one works. If nothing moves for a minute, it ends itself and launchd
starts it again.

**The disk is full.** 64 MB are set aside, and given up when the ledger does not
fit any more. Before that, below `disk_min`, the logs of jobs that ended more
than an hour ago are deleted, and nothing new starts. A result that cannot be
written is tried again every second until it can. If not even the ledger can be
written when the scheduler starts, it tells everybody who asks, and tries again
every few seconds.

**The disk is slow.** If a request cannot be written down in time, the answer is
`disk_slow`: then nobody knows yet whether it was accepted. Sending it again
with the same `--request-id` finds out and never runs it twice.

## What is on the disk

Everything is in `~/.smartqueue`, which only you can read:

| | |
|---|---|
| `config.toml` | the settings |
| `config.applied.toml` | the settings in use, as `reload` has taken them |
| `config.before-upgrade.toml` | the settings as they were before an update has [renewed the comments](install.md#installing-and-removing-it) in them |
| `ledger.db` | every job and every step, in SQLite |
| `ledger.before-upgrade.db` | the ledger as it was before an update has changed it, for 30 days (`keep_days`) |
| `jobs/7/attempt-1.log` | what the first run of job 7 has printed |
| `logs/` | the log of the scheduler, and `signals.jsonl` with every signal that it has sent |
| `smartqueue` | a copy of the program, so that an update does not get in the way of what runs |
| `command.json` | where `setup` was started from, so that `uninstall` finds the command |
| `spare` | 64 MB for the day when the disk is full |

The environment of a job is kept there as well, because the job may have to run
again. **If there are passwords or tokens in it, they are in that file**, which
only you can read. It is deleted once the job has succeeded. If it has not, it
stays until the job is deleted, after 30 days (`keep_days`).

Of a run that prints without end only the last 50 MB (`log_max`) are kept. The
file keeps its length, and its beginning then reads as zeros.

A job that has ended leaves about 25 KB of small files besides its log. With
1000 jobs a day that is 0.8 GB until the first ones are 30 days old, and then it
should stay like that. The scheduler takes about 5 MB of memory, and about 1 MB
more for each 1000 jobs that it still knows; with 30 000 it had 19 MB.

Old things go by themselves, once an hour, or after a minute if much has been
written. Logs take the most space and go first: a day after the end of their job
(`log_keep`), or earlier if all of them together take more than `log_total`. If
you need the output for longer, let the job write it to a file of its own, or
change `log_keep`. What is known about a job stays for 30 days (`keep_days`):
its command, when it ran, how it ended and how much memory it used. Jobs that
have not ended are never touched.

## For scripts and programs

With `--json` every command that asks the scheduler answers with one JSON
object, also if something is wrong: `code` says what, in one word, `message` in
a sentence, and `advice` what to do about it.

`settings --json` has `answered_by`: `scheduler`, or `files` if that could not be
asked, and then `notes` says why. Each of the `settings` has its `name`, its
`value` as it can stand in the file, `from` (`default` or `file`), the `default`
on this machine, and `now` if something else comes of it at the moment, such as 4
of `"auto"`. `changed` is true if the file has been changed since the last
`reload`.

`SMARTQUEUE_JOB` is `<ledger id>:<job>:<run>`.

Two variables are for a second scheduler, for example to try something out:
`SMARTQUEUE_HOME` chooses its folder, and `SMARTQUEUE_LABEL` its name for
launchd, which begins with `smartqueue.`. Set both for every command.
