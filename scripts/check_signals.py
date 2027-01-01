#!/usr/bin/env python3
"""Only one function in this repository may signal a process.

Looks through every file for other ways of doing it, and for launchctl outside
of the two places that only ever name our own test jobs, and the one that
registers the scheduler and checks that the name is its own.

    check_signals.py            the files as they are
    check_signals.py --staged   the files as they are about to be committed
    check_signals.py --test     whether this check notices what it should
"""

import pathlib
import re
import subprocess
import sys

THE_PLACE = "src/mac/signal.rs"
THIS_FILE = "scripts/check_signals.py"

FORBIDDEN = [
    (r"\b(kill|killpg|pthread_kill|raise|sigqueue|abort_group)\s*\(\s*[^)\s]", "a direct call"),
    (r"\bfn\s+kill\s*\(", "a function that hides a call"),
    (r"\.\s*(kill|killpg|terminate|send_signal|start_kill)\s*\(", "a method that signals"),
    (r"\b(proc_signal|proc_terminate)\w*", "the system call"),
    (r"\b(pkill|killall|skill)\b", "ending processes by name"),
    (r"(^|[\"'`;&|(\s/])kill\s+(-|\$|%|\d|\{\w)", "the shell command"),
    (r"[\"']((/usr)?/bin/)?kill[\"']", "the program"),
    (r"\blibc::(kill|killpg)\b|\bos\.(kill|killpg)\b", "a reference to the call"),
    (r"launchctl[^\n]*\b(kill|kickstart|remove|stop|reboot|disable|unload|asuser)\b", "launchctl used on others"),
]
# How often, and what has to be in the same file to keep it to our own names.
LAUNCHCTL = {
    "experiments/lab.py": (1, "smartqueue.test."),
    "testkit/src/bin/guard.rs": (2, "smartqueue.test."),
    "src/setup.rs": (1, "checked_label(&label)?"),
}


def names(staged):
    more = [] if staged else ["--others", "--exclude-standard"]
    listed = subprocess.run(["git", "ls-files", "-z", "--cached", *more], capture_output=True)
    if listed.returncode == 0:
        return sorted(set(filter(None, listed.stdout.decode().split("\0"))))
    if staged:
        sys.exit("not a git repository")
    # A copy without git, for example an unpacked download.
    return sorted(str(p) for p in pathlib.Path(".").rglob("*") if p.is_file() and p.parts[0] != "target")


def files(staged):
    for name in names(staged):
        if staged:
            data = subprocess.run(["git", "show", f":{name}"], capture_output=True, check=True).stdout
        else:
            try:
                data = open(name, "rb").read()
            except FileNotFoundError:
                continue
        yield name, data.decode(errors="replace")


def problems(name, text):
    found = []
    if name == THIS_FILE:
        return found
    if name == THE_PLACE:
        used = len(re.findall(r"\bproc_signal_with_audittoken\b", text))
        if used != 2:
            found.append(f"{name}: expected one declaration and one call, found {used} mentions")
        text = re.sub(r"\bproc_signal_with_audittoken\b", "", text)
    for number, line in enumerate(text.splitlines(), 1):
        for pattern, what in FORBIDDEN:
            if re.search(pattern, line):
                found.append(f"{name}:{number}: {what}: {line.strip()[:100]}")
    # Prose may name the tool; code may run it only where that is agreed.
    if not name.endswith(".md"):
        runs = len(re.findall(r"[\"'](?:/bin/)?launchctl[\"']", text))
        places, insists = LAUNCHCTL.get(name, (0, "smartqueue.test."))
        if runs > places:
            found.append(f"{name}: launchctl may be run in {places} places here, found {runs}")
        if runs and insists not in text:
            found.append(f"{name}: runs launchctl without insisting on our own names")
    return found


def test():
    must_find = [
        "unsafe { libc::kill(pid, 9) }", "os.kill(pid, 9)", "os.killpg(0, 9)", "child.kill().unwrap()",
        "process.terminate()", "p.send_signal(9)", 'run(["kill", "-9", pid])', "kill -9 123", "x; kill $PID", 'f"kill {pid}"',
        "killall Finder", "pkill -f name", 'Command::new("/bin/kill")', "let f = libc::kill;",
        'run(["launchctl", "kickstart", "-k", x])', "fn kill(pid: i32) {", "proc_terminate_with_audittoken(t, s)",
        'run(["launchctl", "bootout", "gui/501/com.apple.Finder"])',
    ]
    must_pass = [
        "let kill = force && late;", "if kill {", "killed(15, true)", "// this would kill the job",
        "it was killed by signal 9", "fn kill_a_supervisor(&mut self) {", "raise RuntimeError(x)",
        "launchd restarts it", "signal::send(&ours, who, 9, why, log)",
    ]
    wrong = [s for s in must_find if not problems("example", s)]
    wrong += [s for s in must_pass if problems("example", s)]
    run = 'Command::new("/bin/launchctl")'
    if not problems("src/setup.rs", run) or problems("src/setup.rs", f"checked_label(&label)?; {run}"):
        wrong.append(run)
    for sample in wrong:
        print(f"judged wrongly: {sample}")
    return len(wrong)


def main():
    if "--test" in sys.argv:
        failures = test()
    else:
        found = [p for name, text in files("--staged" in sys.argv) for p in problems(name, text)]
        for problem in found:
            print(problem)
        if found:
            print(f"Use {THE_PLACE} instead.")
        failures = len(found)
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
