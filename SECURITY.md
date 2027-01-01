# Security

## Reporting something

Please report a vulnerability privately, [on GitHub](https://github.com/drshy-org/smartqueue/security/advisories/new):
the **Security** tab of this repository, then **Report a vulnerability**. Do not open
a public issue for it. Say which version it is (`smartqueue version`), which macOS, and how to
make it happen.

Only the newest version gets fixes.

## What it protects, and what it does not

- **A job is a command that runs with your rights**, outside of any sandbox.
  Whoever can submit jobs can do whatever you can. That goes for every program
  that you connect over MCP, even if it runs in a sandbox itself.
- **Other users of the Mac** can neither submit jobs nor read them. The folder
  `~/.smartqueue` is open to you alone, and so is the socket in it. There is no
  network port.
- **The environment of a job is kept in a file** that only you can read, because
  the job may have to run again. If there are passwords or tokens in it, they are
  in that file until the job has succeeded, or for 30 days if it has not.
- **What a job prints is kept** for a day, up to 50 MB of each run.
- **Signals** go only to processes that are proven to belong to a job. Whatever
  cannot be proven is named and left alone. [How that is decided](docs/how-it-decides.md)

It never asks for administrator rights. If something wants them in its name, that
is worth a report.
