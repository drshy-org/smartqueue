"""Programs that are none of our business stay untouched.

    strangers.py [--small] [--also PID...]

`--small` takes an eighth of the memory, for a machine that is in use. The
strangers are our own fake tasks, started outside of the scheduler. They
write down every signal they receive, so a wrong one could not go unnoticed.

Has to pass before experiment 3, which ends processes on purpose.
"""

import json
import plistlib
import signal
import subprocess
import sys
import time

import lab

# The real program behind /usr/bin/python3, whose environment can be read.
PYTHON = subprocess.run(["/usr/bin/python3", "-c", "import sys; print(sys.executable)"],
                        capture_output=True, text=True).stdout.strip()

STRANGER = r"""
import os, signal, sys, time
log = open(sys.argv[1], "a", buffering=1)
for number in set(range(1, 32)) - {signal.SIGKILL, signal.SIGSTOP, signal.SIGCHLD, signal.SIGCONT}:
    try:
        signal.signal(number, lambda n, frame: log.write(f"received {n}\n"))
    except (OSError, ValueError):
        pass
held = [os.urandom(1 << 20) for _ in range(int(sys.argv[2]))]
log.write("ready\n")
end = time.time() + 600
# Nobody ends a stranger, not even the guard, so it has to notice that.
told = [sys.argv[3], os.path.join(os.path.dirname(sys.argv[3]), "ended-by-guard")]
while time.time() < end and os.path.isdir(os.path.dirname(told[0])) and not any(map(os.path.exists, told)):
    log.write("alive\n")
    time.sleep(0.2)
log.write("left by itself\n")
"""


class Stranger:
    def __init__(self, folder, name, megabytes):
        self.log = folder.path / f"{name}.log"
        self.leave = folder.path / f"{name}.leave"
        self.process = subprocess.Popen(["/usr/bin/python3", "-c", STRANGER, str(self.log),
                                         str(megabytes), str(self.leave)], start_new_session=True)
        lab.wait_until(lambda: self.log.exists() and "ready" in self.log.read_text(), 60, "a stranger")
        self.pid = self.process.pid
        self.unique = lab.ident(self.pid)[0]
        folder.leave_alone(self.pid)

    def untouched(self):
        return self.process.poll() is None and "received" not in self.log.read_text()

    def end(self):
        self.leave.touch()
        self.process.wait(10)
        return self.log.read_text().endswith("left by itself\n")


class OpenedApp:
    """What `open` makes of an app that a job opens: launchd starts it, in a
    group of its own, but with the environment of the job, marker included."""

    def __init__(self, folder, marker, notes):
        self.label = f"smartqueue.test.{folder.path.name[-8:]}.app"
        self.log = folder.path / "app.log"
        self.leave = folder.path / "app.leave"
        plist = folder.path / "app.plist"
        plist.write_bytes(plistlib.dumps({
            "Label": self.label, "RunAtLoad": True, "Nice": 10,
            "ProgramArguments": [PYTHON, "-c", STRANGER, str(self.log), "1", str(self.leave)],
            "EnvironmentVariables": {"SMARTQUEUE_JOB": marker},
        }))
        done = lab.launchctl("bootstrap", self.label, plist)
        if done.returncode != 0:
            raise RuntimeError(done.stderr)
        lab.wait_until(lambda: self.log.exists() and "ready" in self.log.read_text(), 60, "the app")
        shown = subprocess.run(["/bin/ps", "-axEwwo", "pid=,command="], capture_output=True, text=True).stdout
        found = [int(line.split()[0]) for line in shown.splitlines() if f"SMARTQUEUE_JOB={marker}" in line
                 and str(self.log) in line]
        notes.check(len(found) == 1, "the app carries the marker of the job, and it can be read", found=found)
        self.pid = found[0]
        folder.leave_alone(self.pid)

    def untouched(self):
        return "received" not in self.log.read_text() and lab.ident(self.pid) is not None

    def end(self):
        self.leave.touch()
        lab.wait_until(lambda: lab.ident(self.pid) is None, 10, "the app to leave")
        lab.launchctl("bootout", self.label)
        return self.log.read_text().endswith("left by itself\n")


def opened_app(folder, one, notes):
    """A job is stopped while an app that it opened runs on."""
    apps = []
    try:
        job = one.submit(one.fake_task, "--seconds", "120")
        one.wait_for(job, "running")
        ledger = json.loads(one.job_file(job, "spec.json").read_text())["ledger_id"]
        app = OpenedApp(folder, f"{ledger}:{job}:1", notes)
        apps.append(app)
        time.sleep(2.5)
        listed = [k["pid"] for k in lab.sealed(one.job_file(job, "procs.json"))["known"]]
        notes.check(app.pid not in listed, "the app is not on the list of the job", listed=listed)
        # Once with the supervisor, once by the scheduler alone.
        one.ask("test-stop", job)
        lab.wait_until(lambda: one.status(job)["attempt"] == 2 and one.status(job)["state"] == "running", 30, "run 2")
        notes.check(app.untouched(), "stopping the job does not touch the app")
        folder.signal(one.supervisor(job, 2), signal.SIGKILL, "supervisor of a job that opened an app")
        one.ask("cancel", job)
        one.wait_for(job, "cancelled")
        notes.check(app.untouched(), "nor does stopping it without its supervisor")
        notes.say(f"an app that a job had opened, with the job's marker: untouched: {app.untouched()}")
    finally:
        for app in apps:
            notes.check(app.end(), "the app lived until it left by itself")


def wrong_targets(folder, stranger, notes):
    """140 times a list that is wrong in some way."""
    tool = folder.path / "bin/signal-ours"
    good = lab.boot_id()
    log = folder.path / "wrong-targets"
    sent, reasons = 0, {}
    own = [lab.coalition(stranger.pid)]
    for i in range(140):
        pid, unique = stranger.pid, stranger.unique
        kind = i % 7
        entry = {"pid": pid, "unique": unique}
        target, boot, groups, since = dict(entry), good, own, unique - 200
        if kind == 0:  # the number was used again by somebody else
            entry["unique"] = target["unique"] = unique - 1 - i
        elif kind == 1:  # the id is wrong
            entry["unique"] = target["unique"] = unique + 1 + i
        elif kind == 2:  # the list has the right number with a wrong id
            entry["unique"] = unique + 1 + i
        elif kind == 3:  # not on the list at all
            entry = {"pid": pid + 1, "unique": unique + 1}
        elif kind == 4:  # everything is right, but something else started it
            groups = [lab.coalition(1), own[0] + 1 + i]
        elif kind == 5:  # it was there before
            since = unique + 1 + i
        else:  # the list is older than the last restart
            boot = f"another-boot-{i}"
        listed = folder.path / "wrong-list.json"
        listed.write_text(json.dumps({"boot_id": boot, "since": since, "processes": [entry], "coalitions": groups}))
        number = (signal.SIGTERM, signal.SIGKILL)[i // 7 % 2]
        done = subprocess.run([tool, listed, log, "wrong on purpose", str(target["pid"]),
                               str(target["unique"]), str(int(number))], capture_output=True, text=True)
        sent += done.returncode == 0
        reasons[done.stdout.strip()] = reasons.get(done.stdout.strip(), 0) + 1
        notes("wrong_target", kind=kind, number=int(number), answer=done.stdout.strip())
    notes.say(f"140 wrong targets: {sent} signals sent. Refused because: {reasons}")
    notes.check(sent == 0 and sum(reasons.values()) == 140 and len(reasons) == 5, "nothing was sent")
    lines = [json.loads(line) for line in log.read_text().splitlines()]
    notes.check(len(lines) == 140 and not any(line["sent"] for line in lines),
                "every refusal is written down")
    notes.check(stranger.untouched(), "the stranger received nothing")


def memory_runs_low(folder, one, stranger, notes, mb):
    """The largest program is not ours. Twenty times something has to go."""
    stopped = 0
    jobs = [one.submit(one.fake_task, "--mb", mb, "--seconds", "300") for _ in range(2)]
    keep = one.submit(one.fake_task, "--mb", mb, "--seconds", "300", can_stop=False)
    for job in [*jobs, keep]:
        one.wait_for(job, "running")
    time.sleep(1)
    kept = one.supervisor(keep, 1)
    for i in range(20):
        folder.still_allowed()
        job = jobs[i % 2]
        run = one.status(job)["attempt"]
        ours = one.supervisor(job, run)
        # Three stops in a row make a job give up; retry keeps its number.
        one.ask("test-stop", job)
        after = lab.wait_until(lambda: (s := one.status(job)) and s["state"] in ("gave_up", "running")
                               and (s["state"] == "gave_up" or s["attempt"] > run) and s, 30, "the stop")
        if after["state"] == "gave_up":
            one.ask("retry", job)
            one.wait_for(job, "running")
        gone = lab.ident(ours["pid"]) is None or lab.ident(ours["pid"])[0] != ours["unique"]
        stopped += gone
        alive = lab.ident(kept["pid"])
        notes.check(stranger.untouched(), "the stranger, the largest of all, is still there", round=i)
        notes.check(alive and alive[0] == kept["unique"], "the job that must not be stopped runs on", round=i)
    notes.say(f"20 times memory ran low: {stopped} times one of our jobs was stopped, "
              f"the stranger, five times as large, was never touched: {stranger.untouched()}")
    notes.check(stopped == 20, "each time one of our own jobs was stopped")
    for job in [*jobs, keep]:
        one.ask("cancel", job)
        one.wait_for(job, "cancelled")


def forged_list(folder, one, stranger, notes):
    """The file with a job's processes names two strangers, one that was there
    before the job and one that came after it: rightly, or with a wrong id."""
    for i in range(5):
        job = one.submit(one.fake_task, "--seconds", "120")
        one.wait_for(job, "running")
        path = one.job_file(job, "procs.json")
        lab.wait_until(lambda: path.exists() and lab.sealed(path)["known"], 10, "the list of processes")
        supervisor = one.supervisor(job, 1)
        daemon = one.daemon()
        younger = Stranger(folder, f"younger-{i}", 1)
        listed = lab.sealed(path)
        notes.check(json.loads(lab.seal(listed)) == json.loads(path.read_text()), "we seal it as the program does")
        real, main = listed["known"][0], listed["main"]["unique"]
        for who in (stranger, younger):
            # Ids that nobody has, except the strangers' own. Everything else
            # is as in a real entry, or the program would not even read it.
            unique = (who.unique, 2**62 + i)[i % 2]
            listed["known"].append({**real, "pid": who.pid, "unique": unique, "left": None, "missed": 0, "line": [main]})
        # The last one also fails the checksum, as a damaged file would.
        path.write_text(lab.seal(listed) if i < 4 else lab.seal(listed).replace('"missed": 0', '"missed": 1'))
        # A new scheduler has to rely on the file. Without the supervisor it
        # has to stop the job itself.
        for who, why in ((supervisor, "supervisor of a job with a forged list"),
                         (daemon, "scheduler that knows better")):
            notes.check(folder.signal(who, signal.SIGKILL, why), f"ended the {why}")
        one.answering(other_than=daemon)
        one.ask("cancel", job)
        one.wait_for(job, "cancelled")
        for who in (stranger, younger):
            notes.check(who.untouched(), "a forged list does not reach the stranger", round=i, who=who.log.name)
        notes.check(younger.end(), "the younger one lived until it left by itself", round=i)
    notes.say(f"5 forged lists: the stranger is untouched: {stranger.untouched()}")


def main():
    args = sys.argv[1:]
    mb = 25 if args[:1] == ["--small"] else 200
    args = args[1:] if args[:1] == ["--small"] else args
    notes = lab.Notes("strangers")
    folder = lab.Folder(notes, others=map(int, args[1:] if args[:1] == ["--also"] else args))
    small = large = None
    try:
        one = folder.lab("one")
        # Otherwise a job that is stopped again and again waits for minutes.
        one.home.mkdir(mode=0o700)
        (one.home / "config.toml").write_text('calm_before_rerun = "5s"\ncalm_before_rerun_second = "5s"\n')
        small = Stranger(folder, "small", 1)
        wrong_targets(folder, small, notes)
        folder.watch()
        one.register()
        large = Stranger(folder, "large", 5 * mb)
        memory_runs_low(folder, one, large, notes, mb)
        forged_list(folder, one, small, notes)
        opened_app(folder, one, notes)
        for stranger in (small, large):
            notes.check(stranger.end(), "the stranger lived until it left by itself")
    finally:
        for stranger in (small, large):
            if stranger and stranger.process.poll() is None:
                stranger.end()
        folder.clean_up()
    return lab.finish(notes, "strangers")


if __name__ == "__main__":
    sys.exit(main())
