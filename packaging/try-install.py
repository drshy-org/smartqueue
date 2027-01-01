#!/usr/bin/env python3
"""Install what is in dist/ as somebody would who has never seen it, use it, and
remove it again. try-install.py DIST|--released [brew] [script]

`dist/` has to be built with ADDRESS=http://127.0.0.1:8123, where this serves it.
With `--released` it takes what has been published, from where the README says.
Meant for a Mac that is thrown away afterwards: it refuses if there already is a
SmartQueue. To try `script` on your own Mac, set HOME, SMARTQUEUE_HOME and
SMARTQUEUE_LABEL (smartqueue.test.…) to others.
"""

import functools
import hashlib
import http.server
import json
import os
import pathlib
import platform
import pwd
import shlex
import shutil
import subprocess
import sys
import threading

PORT = 8123
HOME = pathlib.Path.home()
TAP = "smartqueue/try"
REAL_TAP = "drshy-org/tap"
REAL = "https://github.com/drshy-org/smartqueue/releases/latest/download"
SHELLS = (".zshrc", ".zprofile", ".zshenv", ".zlogin", ".bashrc", ".bash_profile", ".profile")
TOOLS = {"submit", "status", "list", "wait", "cancel", "retry", "logs", "machine"}


def run(*command, ends=0, limit=300, **more):
    """What it says, if it ends as it should."""
    more = {"stdout": subprocess.PIPE, "stderr": subprocess.PIPE, **more}
    done = subprocess.run([str(part) for part in command], text=True, timeout=limit, **more)
    if done.returncode != ends:
        sys.exit(f"FAILED: {command} ended with {done.returncode}, not {ends}\n{done.stdout}\n{done.stderr or ''}")
    return done.stdout


def show(*command, **more):
    """The same, and whoever reads the log sees what somebody at the keyboard would see."""
    names = {str(HOME / ".local/bin/smartqueue"): "~/.local/bin/smartqueue", shutil.which("smartqueue"): "smartqueue"}
    words = [names.get(str(part), str(part)) for part in command]
    line = " ".join(word if word in names.values() else shlex.quote(word) for word in words)
    print("$ " + (words[2] if words[:2] == ["/bin/sh", "-c"] else line))
    said = run(*command, stderr=subprocess.STDOUT, **more)
    print("".join(f"    {line}\n" for line in said.splitlines()), end="", flush=True)
    return said


def check(fine, what):
    if not fine:
        sys.exit(f"FAILED: {what}")
    print(f"  ok: {what}", flush=True)


def traces():
    """Everything with our name, apart from this folder, and the settings of the shells."""
    here = pathlib.Path.cwd().resolve()
    places = [HOME / "Library/LaunchAgents", HOME / ".local", HOME]
    if brew := shutil.which("brew"):
        places += [pathlib.Path(run(brew, "--prefix").strip()) / part for part in ("bin", "opt", "Cellar", "var/homebrew/linked")]
    files = {str(f) for place in places if place.exists() for f in place.iterdir()
             if "smartqueue" in f.name.lower() and not here.is_relative_to(f.resolve())}
    files |= {str(f) for f in (HOME / ".local").rglob("*smartqueue*")}
    shells = {name: hashlib.sha256((HOME / name).read_bytes()).hexdigest() for name in SHELLS if (HOME / name).exists()}
    return files, shells


def running(program):
    """Processes of an installed copy, wherever it was started from."""
    table = run("/bin/ps", "-axo", "pid=,command=")
    ours = (str(program), str(pathlib.Path(os.environ.get("SMARTQUEUE_HOME", HOME / ".smartqueue"))))
    return [line.strip() for line in table.splitlines() if any(f"{place}" in line for place in ours) and " daemon" in line]


def tools(program):
    """What another program gets to see over MCP."""
    asked = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                 "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "try", "version": "1"}}},
             {"jsonrpc": "2.0", "method": "notifications/initialized"},
             {"jsonrpc": "2.0", "id": 2, "method": "tools/list"}]
    said = run(program, "mcp", input="".join(json.dumps(line) + "\n" for line in asked))
    answers = {line["id"]: line for line in map(json.loads, said.splitlines())}
    return {tool["name"] for tool in answers[2]["result"]["tools"]}


def use(program):
    show(program, "version")
    show(program, "setup")
    check(running(program), "`setup` has started it")
    for code in (0, 3):
        job = json.loads(run(program, "submit", "--mem", "0.05", "--can-stop", "yes", "--gpu", "no", "--json", "--",
                             "/bin/sh", "-c", f"echo it has run; exit {code}"))["job"]
        run(program, "wait", job, "--timeout", "180", ends=code)
        check("it has run" in run(program, "logs", job), f"a job that ends with {code} says so, and its output is there")
    said = show(program, "submit", "--mem", "0.1", "--gpu", "no", "--can-stop", "yes", "--", "/bin/sh", "-c", "sleep 3; echo done")
    job = said.split()[1].rstrip(":")
    show(program, "wait", job, "--timeout", "180")
    show(program, "logs", job)
    show(program, "status")
    check(tools(program) == TOOLS, "other programs see its eight tools over MCP")
    show(program, "uninstall", "--yes")
    check(not running(program), "`uninstall` has ended it")


def brew(dist):
    """As with `brew install drshy-org/tap/smartqueue`, or that itself if there is no `dist`."""
    tap = TAP if dist else REAL_TAP
    if dist:
        run("brew", "tap-new", "--no-git", tap)
        folder = pathlib.Path(run("brew", "--repository", tap).strip()) / "Formula"
        folder.mkdir(exist_ok=True)
        shutil.copy(dist / "smartqueue.rb", folder)
    show("brew", "install", f"{tap}/smartqueue", limit=600)
    run("brew", "test", f"{tap}/smartqueue")
    program = pathlib.Path(run("brew", "--prefix").strip()) / "bin/smartqueue"
    use(program)
    check(program.exists(), "`uninstall` leaves to Homebrew what Homebrew has installed")
    show("brew", "uninstall", f"{tap}/smartqueue")
    show("brew", "untap", tap)


def script(dist):
    """The one command, as the README has it."""
    show("/bin/sh", "-c", f"curl -fsSL {f'http://127.0.0.1:{PORT}' if dist else REAL}/install.sh | sh")
    program = HOME / ".local/bin/smartqueue"
    use(program)
    check(not program.exists(), "`uninstall` has removed the command as well")


def main():
    dist = None if sys.argv[1] == "--released" else pathlib.Path(sys.argv[1]).resolve()
    ways = sys.argv[2:] or ["brew", "script"]
    real = pathlib.Path(pwd.getpwuid(os.getuid()).pw_dir)
    test = os.environ.get("SMARTQUEUE_LABEL", "").startswith("smartqueue.test.") and "SMARTQUEUE_HOME" in os.environ
    if (real / ".smartqueue").exists() and not (test and HOME != real):
        sys.exit("there is a SmartQueue on this Mac already, so nothing was tried")
    os.environ.update(HOMEBREW_NO_AUTO_UPDATE="1", HOMEBREW_NO_ANALYTICS="1", HOMEBREW_NO_INSTALL_CLEANUP="1")
    if dist:
        handler = functools.partial(http.server.SimpleHTTPRequestHandler, directory=dist)
        server = http.server.ThreadingHTTPServer(("127.0.0.1", PORT), handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
    before = traces()
    check(not before[0], "nothing of it is here yet")
    for way in ways:
        print(f"{way}, on macOS {platform.mac_ver()[0]}", flush=True)
        {"brew": brew, "script": script}[way](dist)
        after = traces()
        check(after == before, f"nothing is left, and the settings of the shells are as before {sorted(after[0]) or ''}")
    print("PASSED")


if __name__ == "__main__":
    main()
