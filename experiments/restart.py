"""What is left of the queue after the machine has restarted?

    restart.py [--also PID...]

The machine is not restarted. The scheduler and all jobs are ended, and it is
told that this is another start of macOS. Three times, each with a new ledger:

  clean      an ordinary restart: macOS asks everybody to end first
  crash      the power is gone, or the kernel has crashed
  then crash an ordinary restart, and a crash after that

Whether the ledger survives if the power is really cut cannot be seen this way.
"""

import signal
import sys
import threading
import time
import uuid

import lab
from acceptance import alarms

RUNS = 'echo "$SMARTQUEUE_JOB" >> "$1"; [ "${SMARTQUEUE_JOB##*:}" -gt "$2" ] && exit 0; sleep 300'


class Machine:
    """One pretended machine with four jobs, and what is known about them."""

    def __init__(self, one, check):
        self.one, self.check = one, check
        self.marks = one.path / "runs"
        self.marks.mkdir()
        self.jobs = {}

    def submit(self, name, runs=1, **facts):
        """It sleeps in its first runs and is done at once in the one after them."""
        self.jobs[name] = self.one.submit("/bin/sh", "-c", RUNS, "x", str(self.marks / name), str(runs), **facts)
        return self.jobs[name]

    def fill(self):
        for name, facts in {"can stop": {}, "on the GPU": {"gpu": True}, "protected": {"can_stop": False}}.items():
            self.one.wait_for(self.submit(name, mb=100, **facts), "running")
        # There is no room for this one yet.
        self.one.claim(outside_mb=2000)
        self.submit("waits", mb=2500, can_stop=False, runs=0)
        time.sleep(1)
        self.check(self.state("waits") == "queued", "one waits")

    def state(self, name):
        return self.one.status(self.jobs[name]).get("state")

    def runs(self, name):
        path = self.marks / name
        return [int(line.rsplit(":", 1)[1]) for line in path.read_text().splitlines()] if path.exists() else []

    def end_jobs(self):
        """All that the supervisors have started, and the supervisors."""
        one = self.one
        for name, job in self.jobs.items():
            answer = one.job_file(job, "current")
            run = len(self.runs(name))
            paper = one.job_file(job, f"attempt-{run}.start.json")
            if not answer.exists() or not paper.exists():
                continue
            supervisor = one.supervisor(job, run)
            family = [(pid, i[0]) for pid in lab.family(supervisor["unique"]) if (i := lab.ident(pid))]
            for pid, unique in [(supervisor["pid"], supervisor["unique"]), *family]:
                if (i := lab.ident(pid)) and i[0] == unique:
                    one.folder.remember(pid, unique)
                    one.folder.signal({"pid": pid, "unique": unique}, signal.SIGKILL, f"the machine restarts, {name}")

    def restart(self, clean):
        one, old = self.one, self.one.daemon()
        if clean:
            # Everybody is asked to end, the scheduler as well as the jobs.
            one.unregister()
            self.end_jobs()
            one.claim(boot_id=str(uuid.uuid4()), outside_mb=640)
            one.register()
        else:
            # Held first, so that it does not see how its jobs end.
            one.folder.signal(old, signal.SIGSTOP, "nothing moves any more")
            self.end_jobs()
            one.claim(boot_id=str(uuid.uuid4()), outside_mb=640)
            one.folder.signal(old, signal.SIGKILL, "the power is gone")
            one.answering(other_than=old)


def after(m, check, crashed):
    one = m.one
    code, answer = one.ask("list", "--limit", 100)
    known = {j["job"] for part in ("running", "queued", "finished") for j in answer[part]}
    check(set(m.jobs.values()) <= known, "no job is missing", known=known, jobs=m.jobs)
    answer = one.ask("wait", m.jobs["can stop"], "--timeout", 60)[1]
    check((answer["state"], answer["attempt"]) == ("succeeded", 2) and m.runs("can stop") == [1, 2],
          "what may be stopped has run again by itself", answer=answer)
    code, answer = one.ask("wait", m.jobs["protected"], "--timeout", 60)
    check((code, answer["state"]) == (122, "interrupted") and m.runs("protected") == [1],
          "what may not be stopped is said to be interrupted, and has not run again", answer=answer)
    code, answer = one.ask("wait", m.jobs["waits"], "--timeout", 60)
    check((answer["state"], m.runs("waits")) == ("succeeded", [1]), "what waited has run now", answer=answer)
    code, answer = one.ask("wait", m.jobs["on the GPU"], "--timeout", 60)
    slots = one.ask("machine")[1]["gpu"]
    if crashed:
        check(answer["state"] == "interrupted" and m.runs("on the GPU") == [1],
              "the GPU job is interrupted and has not run again", answer=answer)
        check(slots["slots"] == 1, "GPU jobs run one at a time for a day", gpu=slots)
    else:
        check(answer["state"] == "succeeded" and m.runs("on the GPU") == [1, 2], "the GPU job has run again",
              answer=answer)
        check(slots["slots"] == 4, "as many GPU jobs may run at a time as before", gpu=slots)
    for job in one.ask("list")[1]["running"]:
        check(False, "nothing is said to run that does not", job=job)


def clean(m, check):
    m.fill()
    m.restart(clean=True)
    after(m, check, crashed=False)


def crash(m, check):
    m.fill()
    m.restart(clean=False)
    after(m, check, crashed=True)


def then_crash(m, check):
    first = m.submit("before", mb=100)
    m.one.wait_for(first, "running")
    m.restart(clean=True)
    m.one.ask("wait", first)
    del m.jobs["before"]
    m.fill()
    m.restart(clean=False)
    after(m, check, crashed=True)
    # A second time within a day: now somebody has to say that it is all right.
    again = m.submit("GPU again", gpu=True, mb=100)
    m.one.wait_for(again, "running")
    m.restart(clean=False)
    check("gpu_held" in alarms(m.one), "after the second crash there is a warning")
    held = m.submit("GPU held", gpu=True, mb=100, runs=0)
    other = m.submit("no GPU", mb=100, runs=0)
    m.one.ask("wait", other, "--timeout", 30)
    time.sleep(3)
    check((m.state("no GPU"), m.state("GPU held")) == ("succeeded", "queued"), "no GPU job starts, the others do")
    m.one.ask("gpu-resume")
    check(m.one.ask("wait", held, "--timeout", 30)[0] == 0, "until somebody says so")


def main():
    args = sys.argv[1:]
    notes = lab.Notes("restart")
    folder = lab.Folder(notes, others=map(int, args[1:] if args[:1] == ["--also"] else args))
    parts = (clean, crash, then_crash)
    results = {}
    try:
        labs = {part: folder.add(lab.SmallMachine(folder, part.__name__)) for part in parts}
        folder.watch()

        def run(part):
            failures = []

            def check(passed, what, **values):
                if not notes.check(passed, f"{part.__name__}: {what}", **values):
                    failures.append(what)

            one = labs[part]
            try:
                one.register()
                part(Machine(one, check), check)
            except (lab.Gone, TimeoutError, RuntimeError, KeyError, OSError) as error:
                check(False, f"came to its end: {error!r}", list=one.ask("list")[1])
                for job in one.ask("list")[1].get("running", []):
                    one.ask("cancel", job["job"], "--force")
            results[part.__name__] = "failed" if failures else "passed"
            notes.say(f"{results[part.__name__]}  {part.__name__}")

        threads = [threading.Thread(target=run, args=(part,)) for part in parts]
        try:
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
        except BaseException:
            folder.interrupted = True
            for thread in threads:
                if thread.ident:
                    thread.join()
            raise
    finally:
        folder.clean_up()
    notes("results", **results)
    return lab.finish(notes, "restart")


if __name__ == "__main__":
    sys.exit(main())
