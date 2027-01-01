"""End the scheduler and supervisors again and again while jobs run.

Several independent schedulers at once, each with a folder and a label of its own:

  crash      the scheduler is ended 20 times, half of them within 10 seconds of
             its start; after each restart every job is asked to run again
  upgrade    the scheduler is removed from launchd and registered again, 5 times;
             then it is ended 10 times while jobs are just starting
  orphans    only the supervisor is ended, 10 times; then 5 times together with
             the scheduler
  unseen     the same for processes of which nobody can prove where they came
             from: they are found and named, but not stopped
  blocked    5 times the result cannot be stored, because its folder is locked
  full disk  5 times on a small disk image. macOS may ask whoever sits at the
             screen for permission, so this one has to be asked for by name

  exp3.py [--parts crash,upgrade,orphans,unseen,blocked,full_disk] [PID TO WATCH...]

How many copies run is not taken from the scheduler. Each process of a job adds
its mark to a file five times a second, and `ps` is asked as well.
"""

import json
import os
import plistlib
import random
import re
import signal
import subprocess
import sys
import threading
import time
import traceback

import lab

PATIENCE = 240  # seconds for somebody to answer a question of macOS
BEATS = 300  # a fifth of a second each: one minute

SH = """
i=0; while [ $i -lt "$2" ]; do i=$((i+1)); echo "$SMARTQUEUE_JOB $$ $i" >> "$1"; echo "line $i"; sleep 0.2; done
echo "$SMARTQUEUE_JOB $$ end" >> "$1"; exit 3
"""
PYTHON = """
import os, sys, time
path, beats = sys.argv[1], int(sys.argv[2])
def mark(what):
    with open(path, "a") as f: f.write(f"{os.environ['SMARTQUEUE_JOB']} {os.getpid()} {what}\\n")
for i in range(1, beats + 1):
    mark(i); print("line", i, flush=True); time.sleep(0.2)
mark("end"); sys.exit(4)
"""
NODE = """
const fs = require('fs'), path = process.argv[1], beats = +process.argv[2]; let i = 0;
const mark = (w) => fs.appendFileSync(path, `${process.env.SMARTQUEUE_JOB} ${process.pid} ${w}\\n`);
const timer = setInterval(() => { i++; mark(i); fs.writeSync(1, `line ${i}\\n`);
  if (i >= beats) { clearInterval(timer); mark('end'); process.exitCode = 5; } }, 200);
"""
# The same, with a child that is hard to find: it has a session of its own,
# does not hold the lock, and its parent does not wait for it.
SH_FAMILY = "(trap '' HUP; exec /bin/sh -c '%s' x \"$1\" \"$2\") >/dev/null 2>&1 9>&- & " % SH.replace("'", "'\\''") + SH
PYTHON_FAMILY = """
import subprocess, sys
subprocess.Popen([sys.executable, '-c', CODE, *sys.argv[1:]], start_new_session=True,
                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
exec(CODE)
"""
NODE_FAMILY = """
require('child_process').spawn(process.execPath, ['-e', CODE, ...process.argv.slice(1)],
                               {detached: true, stdio: 'ignore'}).unref();
eval(CODE);
"""


# The same once more, but whoever started the child is gone at once, so nobody
# can have seen it. It writes 50 lines and then ends by itself.
UNSEEN = {
    "sh": lambda path, n: ["/bin/sh", "-c", "( (exec /bin/sh -c '%s' x \"$1\" 50) & ) >/dev/null 2>&1 9>&-\n%s" % (
        SH.replace("'", "'\\''"), SH), "x", path, n],
    "python": lambda path, n: ["/usr/bin/python3", "-c", f"CODE = {PYTHON!r}\nimport os, subprocess, sys\n"
                               "if os.fork() == 0:\n"
                               "    subprocess.Popen([sys.executable, '-c', CODE, sys.argv[1], '50'], start_new_session=True,"
                               " stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\n"
                               "    os._exit(0)\nos.wait()\nexec(CODE)", path, n],
    "node": lambda path, n: [NODE_PROGRAM, "-e", f"const CODE = {json.dumps(NODE)};"
                             "const {spawn} = require('child_process');"
                             "const again = `require('child_process').spawn(process.execPath, ['-e', process.argv[1],"
                             " process.argv[2], '50'], {detached: true, stdio: 'ignore'}).unref()`;"
                             "spawn(process.execPath, ['-e', again, CODE, process.argv[1]], {stdio: 'ignore'});"
                             "eval(CODE);", path, n],
}
# And one that also hides everything else: a session of its own, no lock, and a
# program of macOS, whose environment cannot be read.
HIDDEN = lambda path, n: ["/usr/bin/python3", "-c", f"CODE, SH = {PYTHON!r}, {SH!r}\nimport os, sys\n"
                          "if os.fork() == 0:\n"
                          "    os.setsid()\n"
                          "    if os.fork(): os._exit(0)\n"
                          "    os.closerange(0, 100); os.open('/dev/null', os.O_RDWR); os.dup(0); os.dup(0)\n"
                          "    for fd in range(3): os.set_inheritable(fd, True)\n"
                          "    os.execv('/bin/sh', ['sh', '-c', SH, 'x', sys.argv[1], '50'])\n"
                          "os.wait()\nexec(CODE)", path, n]


def node():
    found = subprocess.run(["/usr/bin/which", "node"], capture_output=True, text=True).stdout.strip()
    return os.path.realpath(found) if found else None


NODE_PROGRAM = node()
KINDS = {
    "sh": (3, lambda path, n: ["/bin/sh", "-c", SH, "x", path, n]),
    "python": (4, lambda path, n: ["/usr/bin/python3", "-c", PYTHON, path, n]),
    "node": (5, lambda path, n: [NODE_PROGRAM, "-e", NODE, path, n]),
}
FAMILIES = {
    "sh": lambda path, n: ["/bin/sh", "-c", SH_FAMILY, "x", path, n],
    "python": lambda path, n: ["/usr/bin/python3", "-c", f"CODE = {PYTHON!r}\n{PYTHON_FAMILY}", path, n],
    "node": lambda path, n: [NODE_PROGRAM, "-e", f"const CODE = {json.dumps(NODE)};{NODE_FAMILY}", path, n],
}


class Task:
    """One job, and what can be learned about it without asking the scheduler."""

    count = 0

    def __init__(self, one, kind, beats=BEATS, command=None, request=None):
        Task.count += 1
        self.one, self.kind, self.beats = one, kind, beats
        self.marks = one.folder.path / f"marks-{one.name}-{Task.count}"
        self.code, make = KINDS[kind]
        make = command or make
        self.request = request or f"{one.name}-{Task.count}"
        self.command = [str(part) for part in make(str(self.marks), str(beats))]
        self.job = None

    def submit(self):
        code, answer = self.one.ask("submit", "--mem", "0.1", "--can-stop", "yes", "--gpu", "no",
                                    "--request-id", self.request, "--", *self.command)
        if code == 0:
            self.job = answer["job"]
        return code == 0

    def lines(self):
        """(run, pid, mark) in the order in which they were written."""
        try:
            lines = [line.split() for line in self.marks.read_text().splitlines()]
        except FileNotFoundError:
            return []
        return [(int(marker.rsplit(":", 1)[1]), int(pid), mark) for marker, pid, mark in lines]

    def runs(self):
        return sorted({run for run, _, _ in self.lines()})

    def overlaps(self):
        """Marks of an older run after the first mark of a newer one."""
        newest, wrong = 0, 0
        for run, _, _ in self.lines():
            newest = max(newest, run)
            wrong += run < newest
        return wrong

    def copies_now(self):
        """Processes of this job whose parent is not one of them, says `ps`."""
        table = subprocess.run(["/bin/ps", "-axo", "pid=,ppid=,stat=,command="], capture_output=True, text=True).stdout
        found = {}
        for line in table.splitlines():
            pid, parent, state, command = line.split(None, 3) if len(line.split(None, 3)) == 4 else (0, 0, "Z", "")
            if str(self.marks) + " " in command + " " and "Z" not in state and "smartqueue submit" not in command:
                found[int(pid)] = int(parent)
        return sum(parent not in found for parent in found.values())

    def check_whole(self, notes, where):
        """It ran exactly once, from the first to the last line, and the exit code is known."""
        answer = self.one.status(self.job)
        marks = [mark for _, _, mark in self.lines()]
        whole = marks == [str(i) for i in range(1, self.beats + 1)] + ["end"]
        log = self.one.job_file(self.job, "attempt-1.log").read_text()
        logged = log == "".join(f"line {i}\n" for i in range(1, self.beats + 1))
        coded = answer.get("exit_code") == self.code and answer.get("state") == "failed" and answer["attempt"] == 1
        notes("task", where=where, kind=self.kind, whole=whole, logged=logged, coded=coded, answer=answer)
        notes.check(whole, f"{where}: the {self.kind} job was not disturbed", marks=len(marks))
        notes.check(logged, f"{where}: the log of the {self.kind} job is complete")
        notes.check(coded, f"{where}: the exit code of the {self.kind} job is known", answer=answer)
        return whole and logged and coded


def ask_for_another(tasks, notes, tally):
    """Insist on a second copy of every job that runs. It must be refused."""
    for task in tasks:
        state = task.one.status(task.job).get("state")
        # One that ends while we ask may run again, and there is nothing wrong with that.
        if state not in ("running", "stopping", "queued") or len(task.lines()) > task.beats - 10:
            continue
        code, answer = task.one.ask("test-rerun", task.job)
        tally["asked"] += 1
        tally["refused"] += answer.get("code") == "still_running"
        notes("rerun", job=task.job, before=state, answer=answer)
    for _ in range(3):
        for task in tasks:
            copies = task.copies_now()
            tally["most copies"] = max(tally["most copies"], copies)
            notes.check(copies <= 1, "never more than one copy", kind=task.kind, copies=copies)
        time.sleep(0.1)


def open_files(pids):
    if not pids:
        return {}
    done = subprocess.run(["/usr/sbin/lsof", "-nP", "-w", "-Fn", "-p", ",".join(map(str, pids))],
                          capture_output=True, text=True).stdout
    found, pid = {}, None
    for line in done.splitlines():
        if line[0] == "p":
            pid = int(line[1:])
            found[pid] = []
        elif line[0] == "n":
            found[pid].append(line[1:])
    return found


def check_open_files(one, tasks, notes):
    """Neither jobs nor their supervisors may hold anything of the scheduler."""
    checked = 0
    for task in tasks:
        supervisor = one.supervisor(task.job, 1)
        for pid, names in open_files([supervisor["pid"], *lab.family(supervisor["unique"])]).items():
            bad = [n for n in names if re.search(r"ledger\.db|\.sock|scheduler\.lock", n)]
            notes("open_files", pid=pid, program=lab.program(pid), files=names)
            notes.check(not bad, "holds nothing of the scheduler", pid=pid, files=bad)
            checked += 1
    notes.check(checked >= 2 * len(tasks), "open files could be read", checked=checked)
    return checked


def empty_shells(pids):
    """Zombies among the children of these processes."""
    table = subprocess.run(["/bin/ps", "-axo", "pid=,ppid=,stat="], capture_output=True, text=True).stdout
    rows = [line.split() for line in table.splitlines()]
    return [int(pid) for pid, parent, state in rows if state.startswith("Z") and int(parent) in pids]


def crash(one, notes, result):
    daemon = one.register()
    tally = {"asked": 0, "refused": 0, "most copies": 0}
    restarts = {"old": [], "young": []}
    answered = {"old": [], "young": []}
    tasks, done, whole, checked = [], 0, 0, 0
    plan = ["old", "young"] * 10
    while plan or tasks:
        one.folder.still_allowed()
        if not tasks and plan:
            tasks = [Task(one, kind) for kind in KINDS]
            for task in tasks:
                notes.check(task.submit(), "accepted")
            for task in tasks:
                one.wait_for(task.job, "running")
            if not checked:
                checked = check_open_files(one, tasks, notes)
        if all(one.status(task.job).get("finished") for task in tasks):
            whole += sum(task.check_whole(notes, "crash") for task in tasks)
            done += len(tasks)
            notes.check(not empty_shells([daemon["pid"]]), "no empty shells")
            tasks = []
            continue
        age = time.time() - lab.started_at(daemon["pid"])
        if not plan or (plan[0] == "old" and age < 10.5):
            time.sleep(0.2)
            continue
        kind = plan.pop(0)
        if kind == "young":
            time.sleep(random.uniform(0, 5))
            age = time.time() - lab.started_at(daemon["pid"])
            notes.check(age < 10, "ended within 10 seconds of its start", age=age)
        ended = time.time()
        notes.check(one.folder.signal(daemon, signal.SIGKILL, f"crash, {kind}"), "the scheduler was ended")
        daemon = one.answering(other_than=daemon)
        answered[kind].append(time.time() - ended)
        ask_for_another(tasks, notes, tally)
        restarts[kind].append(lab.started_at(daemon["pid"]) - ended)
        notes("restart", kind=kind, age=age, launched_after=restarts[kind][-1], answered_after=answered[kind][-1])
    result.update(tally, jobs=done, whole=whole, files_checked=checked)
    for kind in restarts:
        result[f"{kind}: launchd restarts after"] = lab.Series(restarts[kind])
        result[f"{kind}: answers after"] = lab.Series(answered[kind])
    notes.check(sum(map(len, restarts.values())) == 20, "ended 20 times")
    notes.check(tally["asked"] == tally["refused"], "every second copy was refused", **tally)


def upgrade(one, notes, result):
    one.register()
    tally = {"asked": 0, "refused": 0, "most copies": 0}
    tasks = [Task(one, kind) for kind in KINDS]
    for task in tasks:
        notes.check(task.submit(), "accepted")
    for task in tasks:
        one.wait_for(task.job, "running")
    away = []
    for _ in range(5):
        one.folder.still_allowed()
        time.sleep(2)
        begun = time.time()
        one.unregister()
        notes.check(not one.registered() and one.daemon() is None, "the scheduler is gone")
        time.sleep(1)
        notes.check(all(task.copies_now() == 1 for task in tasks), "the jobs go on without it")
        one.register()
        away.append(time.time() - begun - 1)
        ask_for_another(tasks, notes, tally)
    for task in tasks:
        one.wait_for(task.job, "failed", limit=90)
    result["registered again"] = len(away)
    result["seconds away"] = lab.Series(away)
    result["jobs"], result["whole"] = len(tasks), sum(task.check_whole(notes, "upgrade") for task in tasks)
    result.update(tally)
    notes.check(tally["asked"] == tally["refused"], "every second copy was refused", **tally)

    # Not asked for, but the most delicate moment: jobs that are just starting.
    # Three short ones, which may be over before the scheduler is back, only
    # get the same request once more, as from a client after an error. Three
    # long ones certainly still run then. For them a second copy is demanded.
    ran = {"jobs": 0, "ran twice": 0, "never ran": 0}
    again = {"asked": 0, "refused": 0, "not begun yet": 0, "most copies": 0}
    for i in range(10):
        one.folder.still_allowed()
        daemon = one.daemon()
        short = [Task(one, kind, beats=10) for kind in KINDS]
        long = [Task(one, kind, beats=75) for kind in KINDS]
        tasks = [task for pair in zip(short, long) for task in pair]
        ended = threading.Timer(random.uniform(0, 0.16), one.folder.signal,
                                (daemon, signal.SIGKILL, "crash while jobs start"))
        ended.start()
        for task in tasks:
            task.submit()
        ended.join()
        one.answering(other_than=daemon)
        for task in tasks:
            notes.check(task.submit(), "accepted in the end")
        for task in long:
            code, answer = one.ask("test-rerun", task.job)
            again["asked"] += 1
            again["refused"] += answer.get("code") == "still_running"
            # Withdrawn before the command was started. Then it starts anew.
            again["not begun yet"] += code == 0 and answer.get("state") in ("queued", "starting")
            notes("rerun", round=i, job=task.job, code=code, answer=answer, marks=len(task.lines()))
            again["most copies"] = max(again["most copies"], task.copies_now())
        for task in tasks:
            answer = one.wait_for(task.job, "failed", limit=90)
            lines = task.lines()
            runs, ends = task.runs(), [run for run, _, mark in lines if mark == "end"]
            whole = [mark for _, _, mark in lines] == [str(n) for n in range(1, task.beats + 1)] + ["end"]
            ran["jobs"] += 1
            ran["ran twice"] += len(runs) > 1 or len(ends) > 1
            ran["never ran"] += len(ends) == 0
            notes("start", round=i, kind=task.kind, beats=task.beats, runs=runs, ends=ends, whole=whole, answer=answer)
            notes.check(whole and len(runs) == 1 and answer["attempt"] == runs[0] and answer["exit_code"] == task.code,
                        "a job that was just starting ran exactly once, as a whole", job=task.job, runs=runs)
    result["crashes at the start"], result["a second copy demanded"] = ran, again
    notes.check(ran == {"jobs": 60, "ran twice": 0, "never ran": 0}, "nothing ran twice, nothing was lost", **ran)
    notes.check(again["asked"] == again["refused"] + again["not begun yet"] == 30 and again["most copies"] <= 1,
                "no second copy of a job that had begun", **again)


def orphans(one, notes, result):
    one.register()
    found_all, cleaned, named, readable, seconds = 0, 0, 0, {}, []
    rounds = 15
    for i in range(rounds):
        one.folder.still_allowed()
        kind = list(FAMILIES)[i % 3]
        with_scheduler = i >= 10
        task = Task(one, kind, command=FAMILIES[kind])
        notes.check(task.submit(), "accepted")
        one.wait_for(task.job, "running")
        lab.wait_until(lambda: len({pid for _, pid, _ in task.lines()}) == 2, 20, "both processes")
        time.sleep(1.5)
        supervisor, daemon = one.supervisor(task.job, 1), one.daemon()
        # The truth, from who created whom. `sleep` comes and goes.
        marking = {pid for _, pid, _ in task.lines()}
        family = set(lab.family(supervisor["unique"]))
        notes.check(marking <= family, "both processes descend from the supervisor", marking=marking, family=family)
        readable.setdefault(kind, marker_readable(marking))
        identities = {pid: lab.ident(pid)[0] for pid in marking}
        notes.check(one.folder.signal(supervisor, signal.SIGKILL, "only the supervisor"), "the supervisor was ended")
        if with_scheduler:
            one.folder.signal(daemon, signal.SIGKILL, "and the scheduler")
            daemon = one.answering(other_than=daemon)
        time.sleep(1.2)
        listed = lab.sealed(one.job_file(task.job, "procs.json"))
        listed = {k["pid"] for k in listed["known"]}
        answer = one.status(task.job)
        complete = marking <= listed and answer["processes"] >= 2
        named += len(answer.get("left_alone", []))
        found_all += complete
        notes("orphans", kind=kind, with_scheduler=with_scheduler, truth=marking, listed=listed, answer=answer)
        notes.check(complete, "every process that was left is found", truth=marking, listed=listed, answer=answer)
        notes.check(answer["state"] == "running", "the job still counts as running", state=answer["state"])
        code, refusal = one.ask("test-rerun", task.job)
        notes.check(refusal.get("code") == "still_running", "no second copy while something is left", answer=refusal)
        # Now it is stopped for lack of memory, and has to run again by itself.
        begun = time.time()
        one.ask("test-stop", task.job)
        lab.wait_until(lambda: 2 in task.runs(), 40, "the second run")
        seconds.append(time.time() - begun)
        left = [pid for pid, unique in identities.items() if (now := lab.ident(pid)) and now[0] == unique]
        ok = not left and task.overlaps() == 0
        cleaned += ok
        notes.check(ok, "the second run began only after everything was gone", left=left, overlaps=task.overlaps())
        one.ask("cancel", task.job)
        one.wait_for(task.job, "cancelled")
        notes.check(task.overlaps() == 0, "the runs never overlapped")
        notes.check(not empty_shells([daemon["pid"]]), "no empty shells")
    result.update({"supervisor ended": rounds, "everything found": found_all, "nothing left before the second run": cleaned,
                   "processes left behind": 2 * rounds, "of these only named": named,
                   "from stop to second run": lab.Series(seconds), "marker readable": readable})


def unseen(one, notes, result):
    """What is found but cannot be proven to be ours is named and left alone,
    and the job does not run again before it has ended. This counts how much is
    lost by that rule, and what is not even found."""
    one.register()
    tally = {"left behind": 0, "found and stopped": 0, "found, left alone and named": 0, "not found": 0}
    copies, waited = 0, []
    for i in range(3):
        one.folder.still_allowed()
        tasks = [Task(one, kind, beats=BEATS, command=UNSEEN[kind]) for kind in KINDS]
        for task in tasks:
            notes.check(task.submit(), "accepted")
        lab.wait_until(lambda: all(len({pid for _, pid, _ in t.lines()}) == 2 for t in tasks), 20, "all processes")
        time.sleep(1.5)
        supervisors = {task: one.supervisor(task.job, 1) for task in tasks}
        daemon = one.daemon()
        if i:
            for who in supervisors.values():
                one.folder.signal(who, signal.SIGKILL, "only the supervisor")
        if i == 2:
            one.folder.signal(daemon, signal.SIGKILL, "and the scheduler")
            one.answering(other_than=daemon)
            time.sleep(1.2)
        for task in tasks:
            one.ask("test-stop", task.job)
        time.sleep(4)
        for task in tasks:
            pids = {pid for _, pid, _ in task.lines()}
            alive = {p for p in pids if any(p == pid and mark != "end" for _, pid, mark in task.lines()[-3:])}
            answer = one.status(task.job)
            named = {entry["pid"] for entry in answer.get("left_alone", [])}
            gone = pids - {p for p in pids if lab.ident(p)}
            hidden = alive - named - gone
            tally["left behind"] += len(pids)
            tally["found and stopped"] += len(gone)
            tally["found, left alone and named"] += len(named & pids - gone)
            tally["not found"] += len(hidden)
            notes("unseen", round=i, kind=task.kind, pids=pids, gone=gone, named=named, answer=answer)
            notes.check(not hidden, "everything that is left is found", kind=task.kind, hidden=hidden)
            notes.check(task.runs() == [1], "no second run while something is left", runs=task.runs())
            code, refusal = one.ask("test-rerun", task.job)
            notes.check(refusal.get("code") == "still_running", "nor on demand", answer=refusal)
        begun = time.time()
        for task in tasks:
            lab.wait_until(lambda: 2 in task.runs(), 40, "the second run, once the first is over")
            waited.append(time.time() - begun)
            copies += task.overlaps() > 0
            one.ask("cancel", task.job)
        for task in tasks:
            one.wait_for(task.job, "cancelled", limit=40)
            copies += task.overlaps() > 0
    notes.check(copies == 0, "the runs never overlapped", overlaps=copies)
    result.update({**tally, "runs that overlapped": copies})
    # These hide everything there is to hide, except the group they are in.
    noticed, waited_for, together = 0, 0, 0
    for _ in range(3):
        task = Task(one, "python", beats=BEATS, command=HIDDEN)
        task.submit()
        lab.wait_until(lambda: len({pid for _, pid, _ in task.lines()}) == 2, 20, "both processes")
        time.sleep(1.5)
        answer = one.status(task.job)
        pids = {pid for _, pid, _ in task.lines()}
        noticed += any(entry["pid"] in pids for entry in answer.get("left_alone", []))
        one.ask("test-stop", task.job)
        time.sleep(3)
        refusal = one.ask("test-rerun", task.job)[1]
        # Nobody saw whose it is, so the run itself is over, but the next one waits for it by name.
        waits = refusal.get("state") == "requeued" and any(e["pid"] in pids for e in refusal.get("left_alone", []))
        waited_for += task.runs() == [1] and (waits or refusal.get("code") == "still_running")
        lab.wait_until(lambda: 2 in task.runs(), 40, "the second run, once the first is over")
        time.sleep(1)
        together += task.overlaps() > 0
        notes("hidden", answer=answer, pids=pids, refusal=refusal, overlaps=task.overlaps())
        one.ask("cancel", task.job)
        one.wait_for(task.job, "cancelled", limit=40)
    result["hidden on purpose"] = f"3, of which {noticed} were found; overlaps: {together}"
    notes.check(noticed == waited_for == 3 and not together, "even those are found, and nothing runs beside them",
                noticed=noticed, waited_for=waited_for, together=together)
    time.sleep(10)  # The last ones end by themselves.


def marker_readable(pids):
    """Can the environment of these processes be read? `ps` uses the same call."""
    shown = subprocess.run(["/bin/ps", "-Ewwo", "command=", "-p", ",".join(map(str, pids))],
                           capture_output=True, text=True).stdout
    return "SMARTQUEUE_JOB=" in shown


class NobodyAnswered(Exception):
    """macOS asks for permission on the screen, and nobody is there."""


class SmallDisk:
    """A disk of 100 MB in a file. It never shows up in the Finder."""

    def __init__(self, folder, name="disk", mb=100):
        self.folder, self.mb = folder, mb
        self.path = folder.path / name
        self.image = folder.path / f"{name}.dmg"
        self.filler = self.path / "filler"
        self.entry = None

    def attach(self):
        self.path.mkdir()
        outside = os.stat(self.path).st_dev
        for last in (False, True):
            try:
                subprocess.run(["hdiutil", "create", "-quiet", "-size", f"{self.mb}m", "-fs", "APFS", "-volname", "sqtest",
                                self.image], check=True, timeout=60)
                break
            except subprocess.TimeoutExpired:
                # The helper of macOS does not always come back. Python has ended its own child by now.
                self.folder.notes("creating the image hangs", image=str(self.image))
                for entry in self.attached_images().get(str(self.image.resolve()), [])[:1]:
                    subprocess.run(["hdiutil", "detach", "-quiet", entry])
                self.image.unlink(missing_ok=True)
                if last:
                    raise
        done = subprocess.run(["hdiutil", "attach", "-plist", "-nobrowse", "-noautoopen", "-mountpoint", self.path,
                               self.image], check=True, capture_output=True)
        # The whole disk comes first; the volume on it is a part of it.
        self.entry = plistlib.loads(done.stdout)["system-entities"][0]["dev-entry"]
        self.folder.notes("attached", device=self.entry, image=str(self.image))
        size = os.statvfs(self.path).f_blocks * os.statvfs(self.path).f_frsize
        self.device = os.stat(self.path).st_dev
        if self.device == outside or size > self.mb + 1 << 20:
            raise RuntimeError("the small disk is not there")
        # macOS may ask for permission now, and holds whoever wants to write
        # until somebody answers. So let another process try first.
        code = "import sys; open(sys.argv[1], 'w').write('x')"
        first = subprocess.Popen(["/usr/bin/python3", "-c", code, str(self.path / "hello")])
        unique = lab.ident(first.pid)[0]
        self.folder.remember(first.pid, unique)
        try:
            if first.wait(PATIENCE) != 0:
                raise NobodyAnswered("writing to the small disk was refused")
        except subprocess.TimeoutExpired:
            self.folder.signal({"pid": first.pid, "unique": unique}, signal.SIGKILL, "still waiting for permission")
            raise NobodyAnswered("no answer to the question whether we may write to the small disk") from None

    def attached_images(self):
        shown = subprocess.run(["hdiutil", "info", "-plist"], capture_output=True, check=True).stdout
        return {image["image-path"]: [part["dev-entry"] for part in image["system-entities"]]
                for image in plistlib.loads(shown)["images"]}

    def free(self):
        return os.statvfs(self.path).f_bavail * os.statvfs(self.path).f_frsize

    def fill(self):
        """Write until nothing fits any more. Never to any other disk."""
        for size in (1 << 20, 1 << 16, 4096, 512):
            try:
                with open(self.filler, "ab", buffering=0) as out:
                    if os.fstat(out.fileno()).st_dev != self.device:
                        raise RuntimeError("this is not the small disk")
                    while os.fstat(out.fileno()).st_size < self.mb << 20 and out.write(os.urandom(size)) == size:
                        pass
                    os.fsync(out.fileno())
            except OSError:
                pass

    def make_room(self):
        """Even deleting takes some room, so it may need a second try."""
        for _ in range(20):
            try:
                self.filler.unlink(missing_ok=True)
                return
            except OSError:
                os.truncate(self.filler, 0)
                time.sleep(0.1)

    def detach(self):
        """Only our own one: the device has to belong to our image still."""
        if not self.entry:
            return True
        for _ in range(20):
            ours = self.attached_images().get(str(self.image.resolve()), [])
            if self.entry not in ours:
                return not ours
            if subprocess.run(["hdiutil", "detach", "-quiet", self.entry]).returncode == 0:
                return True
            time.sleep(0.5)
        return False

    def check_gone(self, notes):
        mounted = subprocess.run(["/sbin/mount"], capture_output=True, text=True).stdout
        left = {"attached": [i for i in self.attached_images() if self.folder.path.name in i],
                "mounted": [line for line in mounted.splitlines() if self.folder.path.name in line],
                "files": [str(p) for p in (self.image, self.path) if p.exists()]}
        notes.check(not any(left.values()), "nothing is left of the small disk", **left)
        notes.say(f"small disk {self.entry}: detached and deleted, left behind: {left}")


WRITER = """
import sys, time
for i in range(40):
    try: sys.stdout.write(f"line {i} " + "x" * 5000 + "\\n"); sys.stdout.flush()
    except OSError: pass
    with open(sys.argv[1], "a") as f: f.write(f"L:1:1 1 {i}\\n")
    time.sleep(0.1)
sys.stdout = None
import os; os._exit(9)
"""


def blocked(one, notes, result):
    """Like a full disk, for whoever has to store the result."""
    one.register()
    kept, early, seconds = 0, 0, []
    for i in range(5):
        one.folder.still_allowed()
        marks = one.folder.path / f"blocked-marks-{i}"
        job = one.submit("/usr/bin/python3", "-c", WRITER, marks)
        one.wait_for(job, "running")
        time.sleep(1.5)
        files = one.job_file(job, "")
        files.chmod(0o500)
        try:
            if i >= 3:  # and now the scheduler goes down as well
                daemon = one.daemon()
                one.folder.signal(daemon, signal.SIGKILL, "crash while the folder is locked")
                one.answering(other_than=daemon)
            lab.wait_until(lambda: len(marks.read_text().splitlines()) == 40, 30, "the command to end")
            time.sleep(2)
            path = one.job_file(job, "attempt-1.result.json")
            early += path.exists()
            answer = one.status(job)
            notes.check(answer["state"] == "running", "the job is not called finished yet", answer=answer)
            code, refusal = one.ask("test-rerun", job)
            notes.check(code != 0, "and no second copy starts", answer=refusal)
        finally:
            files.chmod(0o700)
        begun = time.time()
        lab.wait_until(path.exists, 30, "the result to be written")
        seconds.append(time.time() - begun)
        answer = one.wait_for(job, "failed", limit=30)
        ok = answer["exit_code"] == 9 and answer["attempt"] == 1 and len(marks.read_text().splitlines()) == 40
        kept += ok
        notes.check(ok, "the result was kept and the job ran once", answer=answer)
    result.update({"result could not be stored": 5, "stored all the same": early, "results kept": kept,
                   "stored after": lab.Series(seconds)})


def full_disk(one, notes, result, disk):
    # The scheduler may have to wait for permission as well.
    try:
        one.register(limit=PATIENCE)
    except TimeoutError:
        raise NobodyAnswered("the scheduler cannot use the small disk") from None
    kept, while_full, answered = 0, 0, 0
    for i in range(5):
        one.folder.still_allowed()
        marks = one.folder.path / f"disk-marks-{i}"
        job = one.submit("/usr/bin/python3", "-c", WRITER, marks)
        one.wait_for(job, "running")
        time.sleep(0.5)
        disk.fill()
        free = disk.free()
        if i >= 3:  # and now the scheduler goes down as well
            daemon = one.daemon()
            if daemon:
                one.folder.signal(daemon, signal.SIGKILL, "crash while the disk is full")
        ended = lambda: marks.exists() and len(marks.read_text().splitlines()) == 40
        end = time.time() + 30
        while not ended() and time.time() < end:
            disk.fill()
            time.sleep(0.2)
        until = time.time() + 3
        while time.time() < until:
            disk.fill()
            time.sleep(0.2)
        path = one.job_file(job, "attempt-1.result.json")
        early = path.exists()
        while_full += early
        code, answer = one.ask("status", job)
        answered += code == 0
        notes("full", round=i, free_bytes=free, result_while_full=early, answer=answer)
        # A new job must not be taken in without its files being safe.
        code, refused = one.ask("submit", "--mem", "0.1", "--can-stop", "yes", "--gpu", "no", "--", "/usr/bin/true")
        notes("submit_while_full", code=code, answer=refused)
        disk.make_room()
        begun = time.time()
        lab.wait_until(path.exists, 30, "the result to be written")
        waited = time.time() - begun
        one.answering()
        answer = one.wait_for(job, "failed", limit=30)
        ending = json.loads(path.read_text())["ending"]
        ok = ending == {"kind": "exited", "code": 9, "after_stop": False} and answer["exit_code"] == 9
        kept += ok
        notes("result", round=i, seconds_after_room=waited, ending=ending, answer=answer)
        notes.check(ok, "the result was kept", ending=ending, answer=answer)
        notes.check(answer["attempt"] == 1, "it did not run again")
        if code == 0:
            one.ask("wait", refused["job"])
    result.update({"disk full": 5, "results kept": kept, "written while still full": while_full,
                   "scheduler answered while full": answered})


def everyone():
    """All processes of the machine: id -> number, start, name."""
    return {i[0]: (pid, lab.started_at(pid), os.path.basename(lab.program(pid)) or "?")
            for pid in lab.all_pids() if (i := lab.ident(pid))}


def main():
    args = sys.argv[1:]
    chosen = ["crash", "upgrade", "orphans", "unseen", "blocked"]
    if args[:1] == ["--parts"]:
        chosen, args = args[1].split(","), args[2:]
    others = [int(a) for a in args if a != "--also"]
    notes = lab.Notes("exp3")
    folder = lab.Folder(notes, others=others)
    before = everyone()
    notes("before", processes=before)
    disk = None
    results, labs = {}, {}
    try:
        parts = [part for part in (crash, upgrade, orphans, unseen, blocked) if part.__name__ in chosen]
        labs = {part.__name__: folder.lab(part.__name__) for part in parts}
        runs = [(part,) for part in parts]
        if "full_disk" in chosen:
            disk = SmallDisk(folder)
            disk.attach()
            # Its log is on the small disk too, as it would be in real life.
            labs["full_disk"] = folder.lab("full_disk", home=disk.path / "home", log=disk.path / "daemon.log")
            runs.append((full_disk, disk))
        folder.watch()

        def run(part, *more):
            result = results.setdefault(part.__name__, {})
            begun = time.time()
            try:
                part(labs[part.__name__], notes, result, *more)
            except Exception as error:
                notes("traceback", part=part.__name__, text=traceback.format_exc())
                notes.check(False, f"{part.__name__} came to its end", error=repr(error))
                # Its jobs would run on without anybody who looks after them.
                try:
                    for job in labs[part.__name__].ask("list")[1]:
                        labs[part.__name__].ask("cancel", job["job"])
                    time.sleep(12)
                except Exception as another:
                    notes("not_cancelled", part=part.__name__, error=repr(another))
            notes.say(f"{part.__name__}: {time.time() - begun:.0f} s\n  " + "\n  ".join(f"{k}: {v}" for k, v in result.items()))

        threads = [threading.Thread(target=run, args=args) for args in runs]
        for thread in threads:
            thread.start()
        try:
            for thread in threads:
                thread.join()
        except BaseException:
            # Nothing may go on while the folder and the disk are taken away.
            folder.interrupted = True
            for thread in threads:
                thread.join()
            raise
    finally:
        if disk:
            if "full_disk" in labs:
                labs["full_disk"].unregister()
                labs["full_disk"].gather()
                kept = notes.path.with_suffix("") / "full_disk"
                kept.mkdir(parents=True, exist_ok=True)
                subprocess.run(["/bin/cp", "-R", str(disk.path / "home/logs"), str(disk.path / "daemon.log"), str(kept)])
                time.sleep(1)
            notes.check(disk.detach(), "the small disk is gone")
        folder.clean_up()
        if disk:
            disk.check_gone(notes)
    notes("results", **results)
    after = everyone()
    gone = {i: v for i, v in before.items() if i not in after}
    notes("after", processes=after, gone=gone)
    notes.say(f"other programs: {len(before)} before, {len(gone)} of them have ended meanwhile: "
              f"{sorted(name for _, _, name in gone.values())}")
    notes.check(all(any(pid == v[0] for v in after.values()) or pid not in [v[0] for v in before.values()]
                    for pid in others), "the programs we watched still run")
    return lab.finish(notes, "experiment 3")


if __name__ == "__main__":
    sys.exit(main())
