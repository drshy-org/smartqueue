# Installing, updating and removing

[Back to the overview](../README.md)

## Installing and removing it

You need macOS 14 or later on Apple silicon. It has been tested on macOS 27.2, and
installed, used and removed again on macOS 26 and 15. Nobody has tried 14 yet.

With [Homebrew](https://brew.sh):

    brew install drshy-org/tap/smartqueue
    smartqueue setup

With one command, which downloads the program that is built already, compares its
SHA-256 with the one that belongs to this version, and puts it into
`~/.local/bin`. It does nothing else: no `sudo`, and no change to the settings of
your shell. `SMARTQUEUE_BIN` chooses another folder.

    curl -fsSL https://github.com/drshy-org/smartqueue/releases/latest/download/install.sh | sh
    ~/.local/bin/smartqueue setup

Or build it yourself. For that you need [Rust](https://rustup.rs) 1.89 or later and
the command line tools of Xcode (`xcode-select --install`), but only to build it.
From [crates.io](https://crates.io/crates/smartqueue), into `~/.cargo/bin`:

    cargo install smartqueue
    smartqueue setup

Or from the repository:

    git clone https://github.com/drshy-org/smartqueue
    cd smartqueue
    cargo build --release                          # takes a few minutes
    mkdir -p ~/.local/bin                          # or any other folder in your PATH
    install target/release/smartqueue ~/.local/bin/
    smartqueue setup

If your shell does not find `smartqueue` then, the folder is not in your `PATH`:
add it, or write `~/.local/bin/smartqueue`. Then try it:

    smartqueue submit --mem 1 --can-stop yes --gpu no -- /bin/sleep 20
    smartqueue wait 2                              # the number that submit has said

`setup` lets launchd run the scheduler, now and after each login, and the first
time it runs one small job to see that everything works. That is job 1. It adds
one file in `~/Library/LaunchAgents` and the folder `~/.smartqueue`, and nothing
else. It neither reads nor changes the settings of other programs. The folder
takes 64 MB from the start, set aside for the day when the disk is full. It
installs no other software and needs no administrator. As long as a job runs or
waits, the Mac does not go to sleep by itself.

For a new version get it in the same way (`brew upgrade smartqueue`, the command
above, `cargo install smartqueue`, or a new build), and run `smartqueue setup` again. Jobs that are
running do not notice, because the scheduler has a copy of the program in its
own folder, and a `smartqueue wait` in another window goes on with the new
scheduler, as long as the two versions understand each other. If the new one
does not work, the one that was there before stays. Use `install` and not `cp`:
macOS kills programs whose file is written over while they run, and that `wait`
is one.

The first time a job reads a folder such as Documents, macOS asks whether
smartqueue may do that. After an update it asks once more, because it does not
recognise the new program. If you allow
it, every job that you submit can read that folder.

This version keeps the output of jobs for a day after they have ended, up to 5 GB
in all, and what is known about them for 30 days. An older one may have kept
more. So after the first update that changes the ledger nothing old is deleted
for a day, unless the disk is nearly full. If you need more than that, set
`log_keep`, `log_total` or `keep_days` in `config.toml` until then, and run
`smartqueue reload`. If you go back to the older version and update again later,
there is no such day.

You can also go back to an older version in the same way. It keeps all jobs, and
ignores what it does not know about them. Only if you have set something in
`config.toml` that it does not know, it starts nothing and names the line: take
it out, and run `smartqueue reload`.

The comments in `config.toml` name every setting with its default. As the last
step of an update `setup` replaces those that an earlier version has written and
that say something else now, and says so. It adds the new settings, also as
comments, but leaves out one whose place is not clear because you have changed
the lines around it.
No setting changes. Your own lines and comments stay as they are, and so does
every line that you have changed, even if it is only by a space. What the file was
like before is in `config.before-upgrade.toml`. If you have put a link there, the
file stays as it is. `smartqueue settings` shows what really counts.

    smartqueue uninstall

lists what it will remove, asks, and removes all of it: the registration, its
file, the folder with the settings, the ledger and the output of all jobs, and
the command itself. `--yes` does not ask. As long as a job is running or waiting
it refuses. Whatever others have put into the folder stays.

The command, such as `~/.local/bin/smartqueue`, is only removed if it is certain
that it is ours and that nobody else needs it:

- `setup` has been started from there, and the folder is `~/.local/bin` or was in
  your `PATH`;
- it is a file and not a link, and neither Homebrew, MacPorts, Nix nor cargo has
  put it there;
- it is the same as what `setup` has installed, byte by byte;
- nothing runs from it, and no other scheduler was set up with it. One that was
  set up with another `HOME` is not noticed.

Otherwise it stays, and `uninstall` says where it is and why. What Homebrew or
cargo has installed they remove themselves, so do that afterwards, with one of:

    brew uninstall smartqueue
    cargo uninstall smartqueue

`--keep-logs` keeps the output of the jobs, the scheduler's own log and a list
of the jobs with their commands (`logs/kept-jobs.jsonl`). Delete `~/.smartqueue`
yourself when you do not need them any more.

If you have deleted the program first, everything else is still there and goes
on working, also after the next login. `~/.smartqueue/smartqueue uninstall`
removes it.

## Building

    cargo build --release
    cargo test                                     # a few minutes; nothing is installed

The command line tools of Xcode compile SQLite into the program. Nothing else is
needed to build it, and none of it to run it. The tests work in folders of their
own and stop nothing but what they have started. That ends with them, also if
they fail, are interrupted or take longer than half an hour: Cargo starts each
test program through [`scripts/tidy.sh`](../scripts/tidy.sh). Tests that pass and
leave something behind have failed. Cargo only does that if it is called in this
folder or below it. With `--manifest-path` from somewhere else nobody looks after
tests that are cut off, and they say so. How to run the experiments is said in
[`bench/`](../bench/README.md).
