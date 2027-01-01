<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/images/logo-dark.svg">
    <img src="docs/images/logo-light.svg" width="104" alt="SmartQueue logo">
  </picture>
</p>

<h1 align="center">SmartQueue</h1>

<p align="center">
  <b>Run as many heavy jobs as fit in your Mac's memory. The rest wait in line.</b><br>
  A small job queue with a command line for you and your scripts, and an MCP server for your AI agents.
</p>

<p align="center">
  <a href="#try-it">Try it</a> ·
  <a href="#for-ai-agents-mcp">For AI agents (MCP)</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#your-own-strategy">Strategy</a> ·
  <a href="#settings">Settings</a> ·
  <a href="#features">Features</a> ·
  <a href="#numbers">Numbers</a> ·
  <a href="docs/guide.md">Guide</a> ·
  <a href="README.zh-CN.md">中文</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/hero-dark.svg">
  <img src="docs/images/hero-light.svg" width="100%" alt="Left: four heavy jobs start at once. Together with macOS and apps they need 9 GB more than the Mac has. Right, with SmartQueue: two run, two wait in line, and each starts by itself as soon as its memory is free. The live CPU and GPU load is shown as well.">
</picture>

<p align="center">
  12 test jobs took <b>30 s</b>; one after another they took 100 s. SmartQueue was killed 78 times on purpose and lost <b>none of 2,783 jobs</b>.<br>
  <a href="#numbers">How it was measured</a>
</p>

## Try it

Put `smartqueue submit` in front of a heavy command and say three things: `--mem`, the most memory it will use at its peak, in GB; `--can-stop`, whether it may be stopped halfway and run again from the start; and `--gpu`, whether it uses the GPU.

```console
$ smartqueue submit --mem 6  --can-stop yes --gpu no -- ./build.sh
…
$ smartqueue submit --mem 30 --can-stop yes --gpu no -- ./test.sh
…
$ smartqueue list
job 2: running
  has run for 4 s, uses 705 MB of 6.0 GB
  command: ./build.sh
job 3: queued (waiting to start: 3.1 GB of memory are missing)
  has waited for 4 s
  command: ./test.sh
…
```

`submit` returns at once. `smartqueue wait 2` waits for job 2 and ends with its exit code, and `smartqueue logs 2` shows the last lines of its output and where all of it is.

**To install it**, you need macOS 14 or later on Apple silicon (tested on macOS 15, 26 and 27). With [Homebrew](https://brew.sh):

```sh
brew install drshy-org/tap/smartqueue
smartqueue setup      # starts it now and after each login
```

Or with one command, which checks the download and puts it into `~/.local/bin`:

```sh
curl -fsSL https://github.com/drshy-org/smartqueue/releases/latest/download/install.sh | sh
~/.local/bin/smartqueue setup
```

Or build it with Rust 1.89 or later: `cargo install smartqueue`, then `smartqueue setup`.

Or build it yourself, with [Rust](https://rustup.rs) 1.89 or later and the Xcode command line tools:

```sh
git clone https://github.com/drshy-org/smartqueue
cd smartqueue
cargo build --release
mkdir -p ~/.local/bin
install target/release/smartqueue ~/.local/bin/
~/.local/bin/smartqueue setup
```

If your shell does not find `smartqueue`, add `~/.local/bin` to your `PATH`. The first time a job reads a folder such as Documents, macOS asks whether smartqueue may do that, and it asks again after each update.

`smartqueue uninstall` lists what it will remove, asks, and removes it, your settings and the output of your jobs included. [More about installing](docs/install.md)

## For AI agents (MCP)

An agent can submit its heavy jobs by itself. SmartQueue is an MCP server too, so any agent or app that speaks MCP can use the same queue as you do.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/agents-dark.svg">
  <img src="docs/images/agents-light.svg" width="100%" alt="An AI agent submits a job over MCP and says that it needs 12 GB. The answer comes at once: job 7 is waiting, 7.8 GB are missing. It starts by itself as soon as it fits. The agent waits for job 7 and learns that it has succeeded, with the last lines of its output.">
</picture>

Add this to the MCP settings of your agent, with your own user name in the path:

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

It gets eight tools: `submit`, `wait`, `status`, `list`, `logs`, `cancel`, `retry` and `machine`. The server also tells the agent which commands belong in the queue and how to use it, and a request sent twice with the same `request_id` runs only once.

Connect only programs you trust: a program that can submit jobs can run any command with your rights, even if the program itself runs in a sandbox. [Setup and permissions](docs/guide.md#programs-that-speak-mcp)

## How it works

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/what-it-looks-at-dark.svg">
  <img src="docs/images/what-it-looks-at-light.svg" width="100%" alt="What it looks at. Memory and GPU shares decide what starts. The CPU and GPU load of the whole Mac is shown live and kept in the record of each job.">
</picture>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/how-it-works-dark.svg">
  <img src="docs/images/how-it-works-light.svg" width="100%" alt="A job that fits runs at once. One that does not fit waits in line and starts when memory is free. Only if memory runs out anyway is the least important job stopped, if you allowed that, and run again later.">
</picture>

A job that was stopped starts again from the beginning. GPU jobs are not stopped this way unless you allow it in the settings. [The exact rules](docs/how-it-decides.md)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/structure-dark.svg">
  <img src="docs/images/structure-light.svg" width="100%" alt="You, your scripts and AI agents submit jobs to one scheduler. It measures the free memory, decides who runs, writes each step to disk first, and gives each job its own supervisor.">
</picture>

## Your own strategy

You decide who goes first. Choose or combine the built-in rules in `~/.smartqueue/config.toml`. There is nothing to program.

Give a job a level with `--level`: `urgent`, `high`, `normal` (the default) or `low`. Jobs submitted from the same folder count as one project. The same five jobs, three strategies:

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/strategy-dark.svg">
  <img src="docs/images/strategy-light.svg" width="100%" alt="The same five waiting jobs under three strategies. By level, then projects take turns: report, website 1, app, website 2, website 3. By level, then first come, first served: report, website 1, website 2, website 3, app. Projects take turns: website 1, app, report, website 2, website 3.">
</picture>

`order = []` is plain first come, first served. A full example:

```toml
# important jobs first, then projects take turns
order = ["level", "turns"]

# keep room for a big job once it has waited 10 minutes, or 3 later ones have passed it
big_job_wait = "10m"
big_job_passes = 3

# keep the two parts below at the end of the file

# all jobs of this project count one level higher
[folder_level]
"/Users/me/website" = "raise"

# a limit of your own: two jobs with `--share license=1` at a time
[shares]
license = 2
```

Run `smartqueue reload` to apply it. To raise only job 7, run `smartqueue level 7 high`.

The safety checks stay on with every strategy: a job only starts when its memory is free, and a job submitted with `--can-stop no` is never stopped to save memory. [All rules](docs/how-it-decides.md#who-starts-and-when)

## Settings

It works without any. To change something, edit `~/.smartqueue/config.toml`, where each setting is explained, and run `smartqueue reload`.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/settings-dark.svg">
  <img src="docs/images/settings-light.svg" width="100%" alt="The main settings and where they act. On the line: big_job_wait and folder_level. On the memory: reserve and gpu_slots. On finished jobs: log_keep and keep_days.">
</picture>

```toml
# leave more room for your other apps
reserve = "25%"

# keep the output of finished jobs for a week
log_keep = "7d"
```

`smartqueue settings` lists every setting that is in effect, and whether it comes from the defaults or from your file.

You can also set how much memory GPU jobs may use together, after how many stops a job is given up, and much more. If there is a mistake in the file, `reload` names the line and keeps the old settings. [All settings](docs/guide.md#settings)

## Features

<table>
  <tr>
    <td width="50%" valign="top"><b>Leaves room for your other apps</b><br>Memory used by your browser and everything else is counted. A job only starts if 15% stays free.</td>
    <td width="50%" valign="top"><b>Tells you why a job waits</b><br>“3.1 GB of memory are missing”, not just “queued”.</td>
  </tr>
  <tr>
    <td valign="top"><b>Runs GPU jobs side by side</b><br>Two at a time, or up to 4 if each asks for a smaller share. Their memory together has a limit, too.</td>
    <td valign="top"><b>Big jobs get their turn</b><br>Smaller jobs may go first. Once a big job has waited 15 minutes, or five later ones have passed it, room is kept for it. Jobs of a higher level still go first.</td>
  </tr>
  <tr>
    <td valign="top"><b>Jobs keep running on their own</b><br>You can update or restart the scheduler at any time. Running jobs do not notice, and it carries on from its records.</td>
    <td valign="top"><b>Leaves other programs alone</b><br>It only stops a process if it saw that one of its own jobs started it. <a href="bench/README.md#three-hours-of-small-jobs">How this was checked</a></td>
  </tr>
  <tr>
    <td valign="top"><b>Your own strategy</b><br>Important jobs first, projects taking turns, or first come, first served. <a href="#your-own-strategy">You choose</a>, without writing code.</td>
    <td valign="top"><b>Shows how busy your Mac is</b><br>See the CPU and GPU load right now. The record of each job also keeps the load while it ran.</td>
  </tr>
  <tr>
    <td valign="top"><b>By hand, from scripts, from AI agents</b><br>A command line for you, <code>--json</code> for scripts, and an <a href="#for-ai-agents-mcp">MCP server</a> for agents.</td>
    <td valign="top"><b>Small</b><br>One program, about 5 MB of memory when idle. It never changes the settings of other programs.</td>
  </tr>
</table>

## Numbers

| Test | Result |
|---|---|
| Three real GPU jobs: one after another, then together | **173 s → 70 s** |
| Two other real GPU jobs: one after the other, then together | **49 s → 35 s** |
| 12 test jobs: one after another, then all submitted at once | **100 s → 30 s** |
| 2,783 jobs in three hours, while SmartQueue itself was killed 78 times on purpose | **none lost**, none run twice by mistake |
| Half an hour idle | **4.9 MB** of memory, 28 ms of CPU time |
| Automatic tests | **703 passed**, none failed |

Measured in December 2026 on one Mac with 64 GB, with pre-release builds. The real jobs gave the same output together as alone; their time one after another is worked out from single runs. The 12 test jobs show the time saved on waiting for memory: they hold memory and do not compute, and all memory sizes were scaled down to a sixteenth. [All numbers, and how to repeat them](bench/README.md)

## Docs

[Guide](docs/guide.md) · [Installing and removing](docs/install.md) · [Who starts, who is stopped, what is never touched](docs/how-it-decides.md) · [How it is tested](docs/testing.md)

Created and maintained by [@skyve2012](https://github.com/skyve2012).
