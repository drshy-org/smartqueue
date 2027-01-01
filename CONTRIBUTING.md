# Contributing

Thank you for looking into it. For anything bigger than a small fix, please open
an issue first, so that nobody works for nothing.

## Building and testing

You need macOS 14 or later on Apple silicon, Rust 1.89 or later and the command
line tools of Xcode.

    cargo build --release --workspace
    cargo test --workspace
    cargo clippy --workspace --all-targets
    cargo fmt --check
    python3 scripts/check_signals.py

The tests start their own copies in folders of their own. They do not touch a
SmartQueue that is installed, and they end what they have started. Never let a
test, or a copy that you try out, use `~/.smartqueue`: give it a folder with
`SMARTQUEUE_HOME` and a name for launchd with `SMARTQUEUE_LABEL`.

[How it is tested](docs/testing.md) says what is covered and what is not.
`experiments/` has the longer trials, and `bench/` the numbers.

## What a change has to keep

- **Only `src/mac/signal.rs` sends signals.** `scripts/check_signals.py` looks for
  other ways of doing it. If it cannot be proven that a process belongs to a job,
  it is not stopped.
- **No job is lost, and none runs twice by mistake.** Whatever changes how a job
  is stored, started or ended needs a test that cuts it off half-way.
- **It stands on its own.** It needs no other program, does not change the
  settings of others, and does not go to the network.
- **Commands, exit codes and `--json` stay as they are.** Fields may be added.

By sending a change you agree that it is published under the
[MIT license](LICENSE).
