"""What the scheduler does if something of its own breaks.

    recovery.py [PART...] [--also PID...]

  fatal     a version that crashes whenever it starts a job, with 20 jobs waiting
  hangs     nothing moves any more, for example because a system call hangs
  frozen    the whole scheduler stands still, once for a while and once for good.
            A command that waits for a job notices, but not too early
  page      one page of the ledger is overwritten, five different ones
  cut_off   the scheduler is ended again and again while it repairs the ledger
  nonsense  the files of a job are full of nonsense
  slow      memory runs out while the ledger cannot be written for 30 seconds
  two       a second scheduler is started by hand
  ended     the scheduler is ended 20 times: while jobs are handed in, let in,
            running and stopped
  alone     only the supervisor is ended, 20 times, at any moment
  disk      a small disk fills up at every step of a job. macOS may ask whoever
            sits at the screen for permission, so ask for this one by name
  requests  a small disk is full while people ask for something, and while the
            ledger has to be put together again; also by name
  logs      a job writes 300 MB as fast as 20 MB a second, twice, and once its
            supervisor is ended meanwhile; on a disk image of 500 MB, by name
  total     50 jobs write 10 MB each, and all logs together may take 100 MB

As in `acceptance.py`, the machine is a pretended one, but the processes, files
and signals are real.
"""

import errno
import json
import os
import random
import re
import shutil
import signal
import sqlite3
import subprocess
import sys
import threading
import time

import lab
from acceptance import GB, alarms, eat
from exp3 import KINDS, PATIENCE, SmallDisk, Task

# Adds a line to a file for every half second that it runs.
BEATS = 'i=0; while [ $i -lt "$2" ]; do i=$((i+1)); echo "$SMARTQUEUE_JOB $i" >> "$1"; sleep 0.5; done; exit "$3"'


def beats(path, count, code=0):
    return ["/bin/sh", "-c", BEATS, "x", str(path), str(count), str(code)]


def ran_once(path, count):
    """The command has run from the beginning to the end, and only once."""
    lines = path.read_text().splitlines()
    return [int(line.split()[1]) for line in lines] == list(range(1, count + 1))


def crash(one, who, why):
    if not one.folder.signal(who, signal.SIGKILL, why):
        raise RuntimeError(f"not sent: {why}")


def states(one, jobs):
    return {job: one.status(job).get("state") for job in jobs}


def in_a_row(states_of, state):
    return sum(s == state for s in states_of.values())


def fatal(one, check):
    """A version that crashes when it starts a job costs at most one of them."""
    one.claim(outside_mb=4000)
    marks = one.path / "marks"
    marks.mkdir()
    jobs = [one.submit("/bin/sh", "-c", f'echo x >> "{marks}/{n}"', mb=10) for n in range(20)]
    one.claim(outside_mb=640, fatal=True)
    seen, begun = set(), time.time()
    while time.time() - begun < 100:
        code, answer = one.ask("machine")
        seen.update(a["kind"] for a in answer.get("alarms", []))
        one.folder.still_allowed()
        time.sleep(1)
    one.answering()
    now = states(one, jobs)
    failed = in_a_row(now, "failed")
    check(failed <= 1, "at most one has failed", states=now)
    # Two crashes with different jobs are enough to know, and then it holds still.
    # The warning about many crashes would need a third within ten minutes.
    check("scheduler_fault" in seen, "and there is a warning", seen=sorted(seen))
    check(not list(marks.iterdir()), "none has run")
    one.claim(fatal=False)
    # It tries one every ten minutes.
    lab.wait_until(lambda: in_a_row(states(one, jobs), "succeeded") >= 20 - failed, 720, "the others to run", every=2)
    check(True, "with a better version all others run by themselves", seconds=time.time() - begun)
    check(all(f.read_text() == "x\n" for f in marks.iterdir()), "each of them once")
    check("scheduler_fault" not in alarms(one), "and the warning is gone")


def hangs(one, check):
    """If nothing moves for a minute, the scheduler is replaced, and the job does not notice."""
    marks = one.path / "marks"
    job = one.submit(*beats(marks, 220, 3), mb=10)
    one.wait_for(job, "running")
    old, begun = one.daemon(), time.time()
    one.claim(hangs=True)
    try:
        lab.wait_until(lambda: (lab.ident(old["pid"]) or (0,))[0] != old["unique"], 100, "it to end", every=0.2)
    finally:
        one.claim(hangs=False)
    took = time.time() - begun
    check(55 < took < 75, "it gives up after a minute", seconds=took)
    one.answering(other_than=old)
    check(states(one, [job])[job] == "running", "the job still runs")
    code, answer = one.ask("wait", job)
    check((code, answer["attempt"]) == (3, 1) and ran_once(marks, 220), "it has run once, from beginning to end")
    check("nothing has moved" in (one.home / "logs/scheduler.log").read_text(), "the log says why")


class Waiting:
    """A `wait` without a limit, and when it has ended."""

    def __init__(self, one, job):
        self.begun, self.took = time.time(), None
        self.process = subprocess.Popen([one.program, "wait", "--json", str(job)], env=one.env, cwd=one.path,
                                        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                                        text=True)
        self.reader = threading.Thread(target=self.read)
        self.reader.start()

    def read(self):
        self.said, self.errors = self.process.communicate()
        self.took = time.time() - self.begun

    def end(self, limit):
        """Exit code and answer, or None if it still waits."""
        self.reader.join(limit)
        if self.reader.is_alive():
            return None
        return self.process.returncode, json.loads(self.said) if self.said else self.errors


def frozen(one, check):
    """A `wait` ends if the whole scheduler stands still for good, and goes on if it moves again."""
    marks = one.path / "marks"
    half_seconds = 1300
    job = one.submit(*beats(marks, half_seconds, 3), mb=10)
    one.wait_for(job, "running")
    who = one.daemon()

    def freeze():
        if not one.folder.signal(who, signal.SIGSTOP, "the scheduler stands still"):
            raise RuntimeError("not sent")

    def thaw():
        one.folder.signal(who, signal.SIGCONT, "it moves again")

    first = Waiting(one, job)
    time.sleep(200)
    check(first.took is None, "a job that takes long is waited for")
    try:
        freeze()
        time.sleep(100)
        check(first.took is None, "a moment without the scheduler does not end it")
    finally:
        thaw()
    check(one.answering() == who, "the same scheduler goes on")
    second = Waiting(one, job)
    time.sleep(5)
    try:
        freeze()
        begun = time.time()
        code, answer = one.ask("wait", job)
        check(code == 123 and answer["code"] == "daemon_down" and time.time() - begun < 10,
              "one that begins now ends at once", code=code, answer=answer)
        code, answer = one.ask("settings")
        check(code == 0 and answer["answered_by"] == "files", "the settings are read from the files", answer=answer)
        for name, waiting in (("first", first), ("second", second)):
            ended = waiting.end(max(1, begun + 270 - time.time()))
            check(ended and ended[0] == 123 and ended[1]["code"] == "daemon_down", f"the {name} one ends",
                  ended=ended, seconds=time.time() - begun)
            check(time.time() - begun > 100, f"but not at once, the {name} one")
    finally:
        thaw()
    check(one.answering() == who, "the same scheduler goes on again")
    check(states(one, [job])[job] == "running", "the job still runs")
    code, answer = one.ask("wait", job)
    check((code, answer["attempt"]) == (3, 1) and ran_once(marks, half_seconds), "it has run once", answer=answer)
    for waiting in (first, second):
        # Only if one of them has not ended by itself.
        waiting.reader.join()


def some_history(one, half_seconds=30):
    """Two that have ended, one that runs, one that waits. What they are called
    and where the running one leaves its marks."""
    good = one.submit("/usr/bin/true", mb=10)
    bad = one.submit("/bin/sh", "-c", "exit 7", mb=10)
    one.wait_for(good, "succeeded")
    one.wait_for(bad, "failed")
    marks = one.path / f"marks-{good}"
    runs = one.submit(*beats(marks, half_seconds, 5), mb=10)
    one.wait_for(runs, "running")
    waits = one.submit("/usr/bin/true", mb=3300)
    return good, bad, runs, waits, marks


def compare(one, check, how, good, bad, runs, waits, marks, half_seconds=30):
    now = [one.status(job) for job in (good, bad, runs, waits)]
    said = [answer.get("state") for answer in now]
    check(said[:2] == ["succeeded", "failed"] and now[1]["exit_code"] == 7, f"{how}: what has ended is still known",
          states=said)
    check(said[2] == "running", f"{how}: what runs is still running", states=said)
    # It may have been waiting, or somebody may have cancelled it: nobody knows.
    check(said[3] in ("queued", "interrupted"), f"{how}: what waited is not lost", states=said)
    code, answer = one.ask("wait", runs)
    check((code, answer["attempt"]) == (5, 1) and ran_once(marks, half_seconds), f"{how}: it has run once", answer=answer)
    one.ask("cancel", waits)


def page(one, check):
    """One page of the ledger is overwritten. Nothing is lost and nothing runs twice."""
    rebuilt = 0
    for turn in range(5):
        history = some_history(one)
        one.unregister()
        ledger = one.home / "ledger.db"
        size = ledger.stat().st_size
        which = random.randrange(1, size // 4096)
        with open(ledger, "r+b") as file:
            file.seek(which * 4096)
            file.write(os.urandom(4096))
        one.register()
        new = "ledger_rebuilt" in alarms(one)
        one.notes("page", turn=turn, page=which, of=size // 4096, rebuilt=new)
        rebuilt += new
        compare(one, check, f"page {which} of {size // 4096}", *history)
        kept = list(one.home.glob("ledger.broken-*"))
        check(len(kept) >= rebuilt > 0 or not new, "the damaged one has been kept", kept=list(map(str, kept)))
    check(rebuilt > 0, "at least one of them had to be put together again", rebuilt=rebuilt)


def launchd_pid(one):
    """The scheduler, even before it answers. Started by launchd for our label."""
    shown = lab.launchctl("print", one.label).stdout
    found = re.search(r"^\tpid = (\d+)$", shown, re.MULTILINE)
    if not found:
        return None
    pid = int(found[1])
    ident = lab.ident(pid)
    if not ident or lab.program(pid) != one.program:
        return None
    one.folder.remember(pid, ident[0])
    return {"pid": pid, "unique": ident[0]}


def cut_off(one, check):
    """Ended in the middle of a repair, it goes on with it at the next start."""
    many = [one.submit("/bin/sh", "-c", f"exit {n % 5}", mb=10) for n in range(100)]
    for job in many:
        one.ask("wait", job)
    history = some_history(one)
    ends = 0
    one.unregister()
    for old in one.home.glob("ledger.db*"):
        old.unlink()
    lab.launchctl("bootstrap", one.label, one.plist)
    for turn in range(6):
        who = lab.wait_until(lambda: launchd_pid(one), 20, "launchd to start it", every=0.005)
        time.sleep(random.uniform(0.01, 0.3))
        code, _ = one.ask("machine") if turn == 5 else (1, None)
        done = (one.home / "ledger.db").exists()
        if code == 0:
            break
        crash(one, who, f"crash {turn} while the ledger is repaired")
        one.notes("cut_off", turn=turn, ledger_there=done)
        ends += 1
        lab.wait_until(lambda: (lab.ident(who["pid"]) or (0,))[0] != who["unique"], 5, "it to end")
    one.answering(limit=60)
    now = [one.status(job) for job in many]
    right = [a["state"] == ("failed" if n % 5 else "succeeded") and a["exit_code"] == n % 5 for n, a in enumerate(now)]
    check(all(right), f"after {ends} crashes all of the 100 are right", wrong=right.count(False))
    # Six starts of ten seconds each: the job has ended meanwhile.
    good, bad, runs, waits, marks = history
    code, answer = one.ask("wait", runs)
    check((code, answer["attempt"]) == (5, 1) and ran_once(marks, 30), "the running one has run once", answer=answer)
    check(one.status(waits)["state"] in ("queued", "interrupted"), "the one that waited is not lost")
    one.ask("cancel", waits)
    check(one.submit("/usr/bin/true", mb=10) == waits + 1, "the numbers go on")


def nonsense(one, check):
    """Files full of nonsense only matter to the job that they belong to."""
    others = one.path / "others"
    other = one.submit(*beats(others, 120, 4), mb=10)
    for junk in (b"", b"nonsense\n", b'{"value": 1}', os.urandom(500)):
        for name in ("start", "result", "spec", "env"):
            marks = one.path / f"marks-{name}-{len(junk)}"
            runs = one.submit(*beats(marks, 6, 6), mb=10)
            one.wait_for(runs, "running")
            waits = one.submit("/bin/sh", "-c", "exit 8", mb=3300)
            for job in (runs, waits):
                file = one.job_file(job, f"attempt-1.{name}.json" if name in ("start", "result") else f"{name}.json")
                file.write_bytes(junk)
            time.sleep(1.2)
            how = f"{name}.json with {len(junk)} bytes"
            state = one.status(runs)["state"]
            check(state == "running", f"{how}: the running one is not said to be over", state=state)
            code, answer = one.ask("wait", runs, "--timeout", 30)
            check((code, answer.get("attempt")) == (6, 1) and ran_once(marks, 6), f"{how}: it ends as it should",
                  code=code, answer=answer)
            # Let the other one run now.
            one.claim(outside_mb=0)
            code, answer = one.ask("wait", waits, "--timeout", 60)
            check(code != 124 and answer["state"] in ("failed", "interrupted"), f"{how}: the other one comes to an end",
                  code=code, answer=answer)
            one.claim(outside_mb=640)
            one.folder.still_allowed()
    code, _ = one.ask("wait", other)
    check(code == 4 and ran_once(others, 120), "a job that ran all the time has not noticed anything")


def stop_times(one, jobs):
    lines = (one.home / "logs/signals.jsonl").read_text().splitlines() if (one.home / "logs/signals.jsonl").exists() else []
    return [line["at"] / 1000 for line in map(json.loads, lines)
            if line["sent"] and line["signal"] == signal.SIGTERM and any(f"job {j}," in line["why"] for j in jobs)]


def slow(one, check):
    """A ledger that does not answer does not delay a stop, and what was not written is written later."""
    one.configure('calm_before_rerun = "5s"')
    # Of its own, so that every copy is counted, but nothing that the others run meanwhile.
    one.fake_task = str(shutil.copy2(one.fake_task, one.path / "fake-task-slow"))
    took = {}
    for how in ("usual", "slow", "slow, then a crash"):
        job = one.submit(*eat(one, 10, seconds=300), mb=10 * GB)
        one.wait_for(job, "running")
        time.sleep(3)
        lock = None
        if how != "usual":
            lock = sqlite3.connect(one.home / "ledger.db", isolation_level=None, timeout=30)
            lock.execute("BEGIN IMMEDIATE")
        begun = time.time()
        one.claim(outside_mb=50 * GB, pressure=2)
        # It looks once a second, so when it sees this first is a matter of luck.
        lab.wait_until(lambda: one.ask("machine")[1].get("available_gb", 9) < 1, 5, "it to be seen", every=0.02)
        seen = time.time()
        one_sent = lab.wait_until(lambda: stop_times(one, [job]), 30, "the job to be told", every=0.05)
        took[how] = one_sent[0] - seen
        one.claim(outside_mb=10 * GB, pressure=1)
        if lock:
            time.sleep(max(0, 30 - (time.time() - begun)) if how == "slow" else 1)
            if how != "slow":
                old = launchd_pid(one)
                crash(one, old, "crash before the stop is written down")
            lock.execute("ROLLBACK")
            lock.close()
        answer = lab.wait_until(lambda: (lambda a: a if a.get("attempt") == 2 and a["state"] == "running" else None)(
            one.status(job)), 90, "the second run", every=0.2)
        copies = [p for p in lab.all_pids() if lab.program(p) == one.fake_task]
        check(len(copies) == 1, f"{how}: one copy runs", copies=copies, answer=answer)
        one.ask("cancel", job)
        one.wait_for(job, "cancelled")
    check(all(took[how] < took["usual"] + 3 for how in took), "told in time", seconds=took)


def two(one, check):
    """A second scheduler waits, and goes on if the first one ends."""
    marks = one.path / "marks"
    job = one.submit(*beats(marks, 60, 2), mb=10)
    one.wait_for(job, "running")
    first = one.daemon()
    second = subprocess.Popen([one.program, "daemon"], env=one.env, cwd=one.path, stderr=subprocess.DEVNULL)
    who = {"pid": second.pid, "unique": lab.ident(second.pid)[0]}
    one.folder.remember(**who)
    time.sleep(3)
    check(second.poll() is None and one.daemon() == first, "the first one still answers")
    crash(one, first, "end the first of two")
    new = one.answering(other_than=first)
    check(new == who, "the second one goes on", new=new)
    time.sleep(12)
    check(one.daemon() == who, "the one that launchd has started meanwhile waits in turn")
    one.folder.signal(who, signal.SIGTERM, "end the second of two")
    check(second.wait(20) == 0, "it ends when asked")
    one.answering(other_than=who)
    code, answer = one.ask("wait", job)
    check((code, answer["attempt"]) == (2, 1) and ran_once(marks, 60), "the job has run once")


def ended(one, check):
    """Ended while jobs are handed in, let in, running and stopped, the scheduler comes back and knows what is true."""
    daemon = one.daemon()

    def end_it(what):
        nonlocal daemon
        crash(one, daemon, f"the scheduler, while {what}")
        daemon = one.answering(other_than=daemon)

    for turn in range(5):
        one.folder.still_allowed()
        # Whoever gets no answer asks again, with the same id.
        marks = [one.path / f"handed-in-{turn}-{n}" for n in range(6)]
        jobs = {}

        def hand_in(path):
            def once():
                code, answer = one.try_submit(*beats(path, 3), mb=10, options=["--request-id", path.name])
                return answer["job"] if code == 0 else None
            jobs[path] = lab.wait_until(once, 60, "a job to be taken", every=0.1)

        threads = [threading.Thread(target=hand_in, args=(path,)) for path in marks]
        for thread in threads:
            thread.start()
        time.sleep(random.uniform(0, 0.08))
        end_it("jobs are handed in")
        for thread in threads:
            thread.join()
        done = [one.ask("wait", job, "--timeout", 60)[1].get("state") for job in jobs.values()]
        check(len(set(jobs.values())) == 6 and done == ["succeeded"] * 6 and all(ran_once(p, 3) for p in marks),
              "handed in: every job ran, and only once", jobs=list(jobs.values()), done=done)

        # Five of them may begin at the same moment.
        first = one.submit("/bin/sleep", 300, mb=2600)
        one.wait_for(first, "running", limit=60)
        marks = [one.path / f"let-in-{turn}-{n}" for n in range(5)]
        jobs = [one.submit(*beats(path, 4), mb=500) for path in marks]
        check(in_a_row(states(one, jobs), "queued") == 5, "let in: they wait", states=states(one, jobs))
        one.ask("cancel", first)
        one.wait_for(first, "cancelled")
        time.sleep(random.uniform(0, 0.4))
        end_it("jobs are let in")
        done = [one.ask("wait", job, "--timeout", 60)[1].get("state") for job in jobs]
        check(done == ["succeeded"] * 5 and all(ran_once(path, 4) for path in marks), "let in: every job ran, and only once",
              done=done, marks=[path.read_text() if path.exists() else None for path in marks])

        path = one.path / f"runs-{turn}"
        job = one.submit(*beats(path, 40, 7), mb=10)
        one.wait_for(job, "running")
        time.sleep(random.uniform(0, 2))
        end_it("a job runs")
        answer = one.status(job)
        check(answer["state"] == "running" and answer["attempt"] == 1, "running: it says so", answer=answer)
        code, answer = one.ask("wait", job, "--timeout", 60)
        check((code, answer["attempt"]) == (7, 1) and ran_once(path, 40), "running: the job has not noticed", answer=answer)

        job = one.submit(one.fake_task, "--children", 2, "--ignore-term", "--seconds", 300, mb=100)
        one.wait_for(job, "running")
        time.sleep(1)
        family = {pid: lab.ident(pid)[0] for pid in lab.family(one.supervisor(job, 1)["unique"])}
        one.ask("cancel", job)
        time.sleep(random.uniform(0, 3))
        end_it("a job is stopped")
        seen = set()
        lab.wait_until(lambda: seen.add(one.status(job)["state"]) or "cancelled" in seen, 60, "it to be stopped")
        left = [pid for pid, unique in family.items() if (i := lab.ident(pid)) and i[0] == unique]
        check(seen <= {"stopping", "cancelled"} and len(family) >= 3 and not left, "stopped: it says so until all are gone",
              seen=seen, left=left)


def alone(one, check):
    """Only the supervisor is ended, 20 times at any moment, and never are there two copies of a job."""
    most, runs = [], []

    def one_turn(turn):
        kind = list(KINDS)[turn % len(KINDS)]
        task = Task(one, kind, beats=20)
        check(task.submit(), "the job is taken")
        paper = one.job_file(task.job, "attempt-1.start.json")
        lab.wait_until(paper.exists, 30, "the supervisor", every=0.005)
        supervisor = one.supervisor(task.job, 1)
        time.sleep(random.choice([0, random.uniform(0, 0.3), random.uniform(0, 3)]))
        crash(one, supervisor, "only the supervisor")
        copies = 0

        def finished():
            nonlocal copies
            copies = max(copies, task.copies_now())
            return (answer := one.status(task.job)).get("finished") and answer

        answer = lab.wait_until(finished, 120, "the job to end", every=0.1)
        most.append(copies)
        runs.append(answer["attempt"])
        last = [mark for run, _, mark in task.lines() if run == answer["attempt"]]
        check(copies <= 1 and task.overlaps() == 0, "never two copies", copies=copies, lines=task.lines())
        check((answer["state"], answer.get("exit_code")) == ("failed", task.code) and last[-1:] == ["end"],
              "it runs again and ends as it should", answer=answer, last=last)

    failed = []

    def safely(turn):
        try:
            one_turn(turn)
        except (TimeoutError, RuntimeError, KeyError, OSError) as error:
            failed.append(repr(error))

    for batch in range(5):
        one.folder.still_allowed()
        threads = [threading.Thread(target=safely, args=(4 * batch + n,)) for n in range(4)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
    check(not failed and len(most) == 20, "20 times", failed=failed)
    one.notes("alone", most=most, runs=runs)


WRITER = """
import sys, time
begun, line, rest = time.time(), 0, b" " + b"x" * 90 + b"\\n"
while line < 3_000_000:
    sys.stdout.buffer.write(b"".join(b"%08d" % n + rest for n in range(line, line + 10_000)))
    sys.stdout.buffer.flush()
    line += 10_000
    time.sleep(max(0, begun + line / 200_000 - time.time()))
"""


def begins(path):
    """Where a file begins to hold something. Before that it was given back."""
    with open(path, "rb") as file:
        try:
            return os.lseek(file.fileno(), 0, os.SEEK_DATA)
        except OSError as error:
            # It holds nothing at all: the job has not written its first line yet.
            if error.errno != errno.ENXIO:
                raise
            return os.fstat(file.fileno()).st_size


def logs(one, check, small):
    """A log never takes much more than it may, its end is whole, and that goes on without its supervisor.

    What counts is what the file holds. macOS sets up to 17 MB aside for a file
    that grows this fast, which shows on the disk for a while.
    """
    ahead = 17 << 20
    results = {}
    # The scheduler sets 64 MB aside after its start. On a busy disk that takes
    # a while, and must not look as if the log had taken it.
    lab.wait_until((one.home / "spare").exists, 60, "the spare room to be set aside")
    for how in ("with its supervisor", "without its supervisor"):
        free = small.free()
        job = one.submit("/usr/bin/python3", "-c", WRITER, mb=50, can_stop=False)
        one.wait_for(job, "running")
        path, supervisor = one.job_file(job, "attempt-1.log"), one.supervisor(job, 1)
        readings, ended = [], how == "with its supervisor"
        while not one.status(job).get("finished"):
            stat = path.stat()
            holds = stat.st_size - begins(path)
            readings.append((time.time(), stat.st_size, stat.st_blocks * 512, free - small.free(), holds))
            if not ended and stat.st_size > 120 * 10**6:
                crash(one, supervisor, "only the supervisor, while its job writes")
                ended = True
            time.sleep(0.05)
            one.folder.still_allowed()
        time.sleep(2)
        stat, answer = path.stat(), one.ask("logs", job)[1]
        most, taken = max(r[2] for r in readings), max(r[3] for r in readings)
        holds, after = max(r[4] for r in readings), stat.st_size - begins(path)
        one.notes("log", how=how, readings=readings, size=stat.st_size, holds=after, after=stat.st_blocks * 512,
                  answer=answer)
        # It writes 1 MB at once, and we look every 0.05 s, which is another.
        limit, second = 100 << 20, 22 * 10**6
        check(stat.st_size == 300 * 10**6, f"{how}: everything was written", size=stat.st_size)
        check(holds <= limit + second, f"{how}: at most one second more than allowed", most=holds)
        check(after <= limit + 4096, f"{how}: in the end no more than allowed", after=after)
        check(max(most, taken) <= limit + second + ahead, f"{how}: the disk has it back", most=most, taken=taken)
        check(stat.st_blocks * 512 <= limit + ahead, f"{how}: in the end as well", after=stat.st_blocks * 512)
        with open(path, "rb") as log:
            log.seek(-99 * 10**6, os.SEEK_END)
            numbers = [int(line[:8]) for line in log]
        check(numbers == list(range(3_000_000 - len(numbers), 3_000_000)) and len(numbers) == 990_000,
              f"{how}: the last 99 MB are whole", lines=len(numbers))
        check(answer["last_lines"][-1].startswith("02999999 "), f"{how}: the last lines are shown")
        state = "succeeded" if how == "with its supervisor" else "interrupted"
        check(answer["state"] == state, f"{how}: it is {state}", answer=answer["state"], reason=answer["reason"])
        results[how] = f"{holds >> 20} MB at most, {after >> 20} in the end; on the disk {most >> 20} at most"
    one.notes.say(f"300 MB written, 100 MB allowed: {results}")


def total(one, check):
    """All logs together stay below their limit: the oldest go, the newest stay, and nobody touches a running job."""
    limit = 100 << 20
    one.configure('log_total = "100 MB"')
    # 10 MB within a second, which no disk minds.
    write = "import os, time\nfor _ in range(20): os.write(1, (b'x' * 1023 + b'\\n') * 512); time.sleep(0.05)\n"
    python = "/usr/bin/python3"
    stays = one.submit(python, "-c", write + "time.sleep(600)", mb=50)
    first = one.job_file(stays, "attempt-1.log")
    lab.wait_until(lambda: first.exists() and first.stat().st_size == 10 << 20, 30, "the first log to be written")
    untouched = first.stat()
    jobs = [one.submit(python, "-c", f"{write}print('the end of', {n}, flush=True)\nraise SystemExit({n % 3})", mb=900)
            for n in range(50)]
    for job in jobs:
        one.ask("wait", job)
        one.folder.still_allowed()

    def sizes():
        logs = {job: one.job_file(job, "attempt-1.log") for job in [stays, *jobs]}
        return {job: log.stat().st_blocks * 512 for job, log in logs.items() if log.exists()}

    before = sizes()
    # It has looked for what can be deleted when it started. So much has been
    # written since that it does so again after a minute, and not after an hour.
    try:
        lab.wait_until(lambda: sum(sizes().values()) <= limit, 100, "the oldest logs to be deleted", every=0.2)
    except TimeoutError:
        pass
    time.sleep(2)
    after = sizes()
    one.notes.say(f"all logs: {sum(before.values()) >> 20} MB when the last job had ended, "
                  f"{sum(after.values()) >> 20} MB after the next look, {len(after)} of {len(before)} are left")
    check(sum(after.values()) <= limit, "all together are below the limit", mb=sum(after.values()) >> 20)
    now = {job: one.status(job) for job in jobs}
    in_order = sorted(jobs, key=lambda job: (now[job]["updated_at"], job))
    gone = [job for job in in_order if job not in after]
    check(gone and gone == in_order[:len(gone)], "those that ended first are gone", gone=gone, order=in_order)
    check(gone and sum(after.values()) + before[gone[-1]] > limit, "and not more than necessary", left=len(after))
    stat, answer = first.stat(), one.status(stays)
    check((stat.st_ino, stat.st_size, stat.st_blocks) == (untouched.st_ino, untouched.st_size, untouched.st_blocks)
          and answer["state"] == "running" and answer["attempt"] == 1, "the running job and its log are untouched",
          answer=answer)
    for job in jobs:
        n = jobs.index(job)
        code, answer = one.ask("logs", job)
        if job in after:
            right = code == 0 and answer["last_lines"][-1:] == [f"the end of {n}"]
        else:
            right = code != 0 and answer["code"] == "log_cleaned" and "deleted" in str(now[job].get("notes"))
        check(right, "`logs` says what is there" if job in after else "`logs` says that it was deleted", answer=answer)
        check(now[job]["exit_code"] == n % 3 and now[job]["state"] == ("failed" if n % 3 else "succeeded"),
              "how it has ended is still known", answer=now[job])
    one.ask("cancel", stays)
    one.wait_for(stays, "cancelled")


def disk(one, check, small):
    """A full disk loses no result and starts nothing twice, whatever the job was doing."""
    spare = one.home / "spare"
    lab.wait_until(spare.exists, 40, "room to be set aside")
    for step in ("before", "starting", "running", "ending", "stopping"):
        marks = one.path / f"marks-{step}"
        refused = None
        if step == "before":
            small.fill()
            # The spare goes first. What cannot be kept is refused, not lost.
            for n in range(60):
                code, refused = one.try_submit("/usr/bin/true", mb=10, options=["--request-id", f"{step} {n}"])
                if code:
                    break
                small.fill()
            check(code != 0 and refused.get("code") != "no_answer", "a job that cannot be kept is refused",
                  answer=refused, taken=n, spare=spare.exists())
            job = None
        else:
            job = one.submit(*beats(marks, 12, 9), mb=10, options=["--request-id", step])
            if step != "starting":
                one.wait_for(job, "running")
            if step == "ending":
                lab.wait_until(lambda: marks.exists() and len(marks.read_text().splitlines()) >= 11, 30, "it to end soon")
            if step == "stopping":
                one.ask("cancel", job)
            small.fill()
        until = time.time() + 12
        while time.time() < until:
            small.fill()
            time.sleep(0.2)
        seen = alarms(one)
        small.make_room()
        one.answering()
        if job:
            code, answer = one.ask("wait", job, "--timeout", 60)
            if step == "stopping":
                check(code in (120, 9), f"{step}: it is cancelled", code=code, answer=answer)
            else:
                check((code, answer.get("attempt")) == (9, 1) and ran_once(marks, 12) or
                      step == "starting" and code == 9 and ran_once(marks, 12),
                      f"{step}: the result has been kept, and it ran once", code=code, answer=answer)
        check("disk" in " ".join(seen) or "ledger" in " ".join(seen), f"{step}: there was a warning", alarms=seen)
        lab.wait_until(spare.exists, 60, "room to be set aside again")
        after = one.submit("/usr/bin/true", mb=10)
        check(one.ask("wait", after)[0] == 0, f"{step}: afterwards everything goes on")
        one.folder.still_allowed()


def while_full(small, seconds, look):
    """Keep the disk full, and collect what is seen meanwhile."""
    seen, until = [], time.time() + seconds
    while time.time() < until:
        small.fill()
        seen.append(look())
        time.sleep(0.3)
    return seen


def repair_while_full(one, check, small, how):
    """The ledger is gone, and there is no room for a new one. Whoever asks hears that, and nothing is lost."""
    spare = one.home / "spare"
    lab.wait_until(spare.exists, 60, "room to be set aside")
    history = some_history(one, 90)
    one.unregister()
    for old in one.home.glob("ledger.db*"):
        old.unlink()
    if how == "without a spare":
        spare.unlink()
    small.fill()
    lab.launchctl("bootstrap", one.label, one.plist)
    seen = while_full(small, 14, lambda: one.ask("status", history[0]))
    said = sorted({"works" if code == 0 else answer.get("code", "nothing") for code, answer in seen})
    # Without any room there is not even a socket, and then the client says so.
    helpful = [code == 0 or answer.get("code") == "cannot_save" or "the disk is full" in json.dumps(answer)
               for code, answer in seen]
    check(set(said) <= {"works", "cannot_save", "starting", "daemon_down"} and helpful.count(False) <= 4 and helpful[-1],
          f"repair {how}: it works, or says why not", said=said, seen=seen)
    states = {answer["state"] for code, answer in seen if code == 0}
    check(states <= {"succeeded"}, f"repair {how}: nothing is told wrongly", states=states)
    small.make_room()
    one.answering(limit=60)
    check("ledger_rebuilt" in alarms(one), f"repair {how}: there is a new one, and a warning")
    compare(one, check, f"repair {how}", *history, half_seconds=90)
    one.notes.say(f"repair {how}: while the disk was full it said {said}")


def requests(one, check, small):
    """While the disk is full, a request works for good or says that it could not be saved, and nothing is lost."""
    for how in ("with the spare", "without a spare"):
        repair_while_full(one, check, small, how)
        one.folder.still_allowed()

    tries, marks = one.path / "tries", one.path / "marks-long"
    ended = one.submit("/bin/sh", "-c", 'echo x >> "$1"; exit 7', "x", str(tries), mb=10)
    one.wait_for(ended, "failed")
    runs = one.submit(*beats(marks, 400), mb=10)
    one.wait_for(runs, "running")
    waits, other = (one.submit("/usr/bin/true", mb=3200) for _ in range(2))
    (one.home / "config.toml").write_text('reserve = "800 MB"\n')
    # Since the ledger was lost, only one GPU job may run at a time.
    wishes = {
        "reload": (["reload"], lambda: one.ask("machine")[1]["reserve_gb"] > 0.7),
        "retry": (["retry", ended], lambda: one.status(ended)["state"] != "failed" or len(tries.read_text()) > 2),
        "level": (["level", waits, "high"], lambda: one.status(waits)["level"] == "high"),
        "cancel one that waits": (["cancel", other], lambda: one.status(other)["state"] == "cancelled"),
        "cancel one that runs": (["cancel", runs], lambda: one.status(runs)["state"] in ("stopping", "cancelled")),
        "gpu-resume": (["gpu-resume", "--reset"], lambda: one.ask("machine")[1]["gpu"]["slots"] == 4),
    }
    before = {what: is_done() for what, (_, is_done) in wishes.items()}
    check(not any(before.values()), "nothing is as it is asked for yet", before=before)
    small.fill()
    # What was set aside has to be used up first.
    for n in range(60):
        code, refused = one.try_submit("/usr/bin/true", mb=10, options=["--request-id", f"requests {n}"])
        small.fill()
        if code:
            break
    check(refused.get("code") == "cannot_save", "nothing fits any more", answer=refused, taken=n)

    taken = {}
    for what, (wish, is_done) in wishes.items():
        small.fill()
        code, answer = one.ask(*wish)
        taken[what] = code == 0
        check(code == 0 or answer.get("code") in ("cannot_save", "disk_slow"), f"{what}: it says that it is not saved",
              code=code, answer=answer)
        now = is_done()
        check(now == taken[what] or answer.get("code") == "disk_slow", f"{what}: what it says is true", said=answer, done=now)
    one.notes.say(f"with a full disk: {taken}")
    written = marks.read_text() if not taken["cancel one that runs"] else ""
    while_full(small, 3, lambda: one.ask("machine"))
    check(not written or len(marks.read_text()) > len(written), "who could not be cancelled goes on")

    crash(one, one.daemon(), "the scheduler, while the disk is full")
    small.fill()
    time.sleep(2)
    small.make_room()
    one.answering(limit=60)
    for what, (wish, is_done) in wishes.items():
        if taken[what]:
            check(is_done(), f"{what}: it was promised, and is still so after a new start")
            continue
        check(not is_done(), f"{what}: it was refused, and has not happened")
        code, answer = one.ask(*wish)
        check(code == 0 and is_done(), f"{what}: now that there is room it works", code=code, answer=answer)
    code, answer = one.ask("wait", ended, "--timeout", 60)
    check((code, answer["attempt"]) == (7, 2) and tries.read_text() == "x\nx\n", "it has been repeated, and once",
          code=code, answer=answer)
    code, answer = one.ask("wait", runs, "--timeout", 60)
    numbers = [int(line.split()[1]) for line in marks.read_text().splitlines()]
    check(code == 120 and numbers == list(range(1, len(numbers) + 1)), "who is cancelled ran once", code=code, answer=answer)
    one.ask("cancel", waits)
    lab.wait_until((one.home / "spare").exists, 60, "room to be set aside again")
    after = one.submit("/usr/bin/true", mb=10)
    check(one.ask("wait", after)[0] == 0, "afterwards everything goes on")
    check(not alarms(one) or alarms(one) == ["ledger_rebuilt"], "no warning is left", alarms=alarms(one))


PARTS = {f.__name__: f for f in (fatal, hangs, frozen, page, cut_off, nonsense, slow, two, ended, alone, total)}
# How many MB their disk has.
ON_SMALL_DISK = {"disk": (disk, 100), "requests": (requests, 100), "logs": (logs, 500)}


class OnSmallDisk(lab.SmallMachine):
    """Its folder is on the small disk. 10 MB have to stay free there."""

    def __init__(self, folder, name, small):
        self.small = small
        # The disk itself is mounted at the name without `on-`.
        super().__init__(folder, f"on-{name}")

    def prepare(self):
        home = self.small.path / "home"
        home.mkdir(mode=0o700)
        (home / "config.toml").write_text("")
        self.home.joinpath("config.toml").unlink()
        self.home.rmdir()
        self.home.symlink_to(home)


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    chosen = args[:also] or list(PARTS)
    notes = lab.Notes("recovery")
    folder = lab.Folder(notes, others=map(int, args[also + 1:]))
    small, labs = {}, {}
    try:
        for name in ON_SMALL_DISK.keys() & chosen:
            small[name] = SmallDisk(folder, name, ON_SMALL_DISK[name][1])
            small[name].attach()
            labs[name] = folder.add(OnSmallDisk(folder, name, small[name]))
            labs[name].prepare()
        labs.update({name: folder.add(lab.SmallMachine(folder, name)) for name in chosen if name not in small})
        folder.watch()

        def run(name):
            failures, begun = [], time.time()

            def check(passed, what, **values):
                if not notes.check(passed, f"{name}: {what}", **values):
                    failures.append(what)
                return passed

            one, part = labs[name], PARTS.get(name) or ON_SMALL_DISK[name][0]
            try:
                one.register(limit=PATIENCE if name in small else 30)
                part(one, check, small[name]) if name in small else part(one, check)
            except Exception as error:
                check(False, f"came to its end: {error!r}", list=one.ask("list")[1], machine=one.ask("machine")[1])
                one.claim(fatal=False, hangs=False)
                for job in [j["job"] for part in ("running", "queued") for j in one.ask("list")[1].get(part, [])]:
                    one.ask("cancel", job, "--force")
            what = " ".join(part.__doc__.split())
            notes.say(f"{'FAILED' if failures else 'passed'}  {name}: {what}  [{time.time() - begun:.0f} s]")

        # `slow` counts the copies of its task, and memory is only used there.
        threads = [threading.Thread(target=run, args=(name,)) for name in chosen]
        for thread in threads:
            thread.start()
        try:
            for thread in threads:
                thread.join()
        except BaseException:
            folder.interrupted = True
            for thread in threads:
                thread.join()
            raise
    finally:
        for name, its_disk in small.items():
            if name in labs:
                labs[name].unregister()
                labs[name].gather()
                kept = notes.path.with_suffix("") / name
                kept.mkdir(parents=True, exist_ok=True)
                subprocess.run(["/bin/cp", "-R", str(its_disk.path / "home/logs"), str(kept)])
                labs[name].home.unlink()
                time.sleep(1)
            notes.check(its_disk.detach(), "the small disk is gone")
        folder.clean_up()
        for its_disk in small.values():
            its_disk.check_gone(notes)
    return lab.finish(notes, "recovery")


if __name__ == "__main__":
    sys.exit(main())
