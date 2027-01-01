"""Nobody is stopped who should not be, tried out where it would be easy.

    wrong_ones.py [PART...] [--also PID...]

  largest   memory runs out 20 times, and the largest program is a stranger
  stubborn  a GPU job takes no notice of being cancelled for five minutes
  forced    a GPU job is ended by force, and the scheduler goes down meanwhile
  two       the scheduler goes down while two GPU jobs run
  record    whether going through the signals afterwards would notice a wrong one

The parts run side by side, each with a pretended machine of its own, and take
six minutes. The GPU jobs only say that they are some; none uses the GPU.
"""

import json
import signal
import subprocess
import sys
import threading
import time

import lab
from acceptance import alarms
from strangers import PYTHON, STRANGER, Stranger

USUAL, SHORT = {"outside_mb": 640, "pressure": 1}, 3600


def there(who):
    """Whether this very process is still alive."""
    now = lab.ident(who["pid"])
    return bool(now) and now[0] == who["unique"]


def command_of(one, job, run=1):
    """The one process that the supervisor has started."""
    supervisor = one.supervisor(job, run)
    pid = lab.wait_until(lambda: lab.family(supervisor["unique"]), 10, f"the process of job {job}")[0]
    return {"pid": pid, "unique": lab.ident(pid)[0]}


def signals(one, job=None):
    path = one.home / "logs/signals.jsonl"
    lines = map(json.loads, path.read_text().splitlines()) if path.exists() else []
    return [line for line in lines if line["sent"] and (job is None or line["why"].startswith(f"job {job},"))]


class Witness:
    """A job that writes down every signal that it gets, and must not get any."""

    def __init__(self, one, name, holds=1, **facts):
        self.one, self.log, self.leave = one, one.path / f"{name}.log", one.path / f"{name}.leave"
        self.job = one.submit(PYTHON, "-c", STRANGER, self.log, holds, self.leave, **facts)
        one.wait_for(self.job, "running")
        lab.wait_until(lambda: self.log.exists() and "ready" in self.log.read_text(), 30, name)
        self.supervisor, self.command = one.supervisor(self.job, 1), command_of(one, self.job)

    def untouched(self):
        answer = self.one.status(self.job)
        return there(self.supervisor) and there(self.command) and "received" not in self.log.read_text() \
            and (answer.get("state"), answer.get("attempt")) == ("running", 1) and not signals(self.one, self.job)

    def end(self):
        """Whether it has run to its own end, and only once."""
        self.leave.touch()
        code, answer = self.one.ask("wait", self.job, "--timeout", 30)
        return (code, answer.get("attempt")) == (0, 1) and self.log.read_text().endswith("left by itself\n")


def crash(one, why):
    """End the scheduler. Returns the next one, once it answers."""
    old = one.daemon()
    if not one.folder.signal(old, signal.SIGKILL, why):
        raise RuntimeError(f"not sent: {why}")
    return one.answering(other_than=old)


def largest(one, check):
    """Memory runs out 20 times, and the largest program is a stranger. Only
    jobs that may be stopped are, and nobody has cancelled them."""
    one.configure('calm_before_rerun = "5s"\ncalm_before_rerun_second = "5s"')
    stranger = Stranger(one.folder, "largest", 64)
    try:
        task = [one.fake_task, "--mb", 40, "--cap-mb", 40, "--seconds", 600]
        may = [one.submit(*task, mb=60) for _ in range(2)]
        # Of a lower level, and they use more than they have said: they would
        # be the first to go if they could be stopped.
        tempting = {"holds": 34, "mb": 20, "options": ["--level", "low"]}
        spared = {"protected": Witness(one, "protected", can_stop=False, **tempting),
                  "on the GPU": Witness(one, "gpu", gpu=True, **tempting)}
        for job in may:
            one.wait_for(job, "running")
        everyone = [command_of(one, job) for job in may] + [w.command for w in spared.values()]
        time.sleep(1)
        used = [lab.usage(who["pid"])[1] for who in everyone]
        check(lab.usage(stranger.pid)[1] > 1.3 * max(used) and min(used) > 35, "the stranger is the largest",
              stranger=lab.usage(stranger.pid)[1], jobs=used)

        def all_well(when, **values):
            check(stranger.untouched(), f"{when}, the stranger is untouched", **values)
            for name, witness in spared.items():
                check(witness.untouched(), f"{when}, the job that is {name} is untouched", **values)

        def stops():
            """How often each was stopped. It only counts once it is over."""
            now = {job: one.status(job) for job in [*may, *(w.job for w in spared.values())]}
            return {job: answer["memory_stops"] + (answer["state"] == "stopping") for job, answer in now.items()}

        stopped, begun = [], time.time()
        for turn in range(20):
            one.folder.still_allowed()
            before = stops()
            # If macOS calls it critical nobody waits to be sure, so both ways.
            one.claim(outside_mb=SHORT, pressure=(2, 4)[turn % 2])
            try:
                stopped.append(lab.wait_until(
                    lambda: [job for job, times in stops().items() if times > before[job]], 40, "somebody to go"))
            finally:
                one.claim(**USUAL)
            if not check(set(stopped[-1]) <= set(may), "only a job goes that may be stopped", turn=turn, gone=stopped[-1]):
                return
            for job in may:
                if one.wait_for(job, "running", "gave_up", limit=60)["state"] == "gave_up":
                    one.ask("retry", job)
                    one.wait_for(job, "running", limit=60)
            all_well("each time", turn=turn)
        one.notes.say(f"  largest: 20 times in {time.time() - begun:.0f} s memory ran out, and job "
                      f"{', '.join(str(job) for turn in stopped for job in turn)} was stopped", stopped=stopped)
        check(len(stopped) == 20, "each time a job that may be stopped was stopped")
        check(not any("cancel" in json.dumps(one.status(job)) for job in may), "and none of them was cancelled")

        # Nobody is left who may be stopped. That is no reason to take another.
        for job in may:
            one.ask("cancel", job)
            one.ask("wait", job)
        for pressure in (2, 4):
            one.claim(outside_mb=SHORT + 300, pressure=pressure)
            lab.wait_until(lambda: "nobody_to_stop" in alarms(one), 30, "a warning")
            time.sleep(15)
            all_well("with nobody left to stop", pressure=pressure)
            one.claim(**USUAL)
            lab.wait_until(lambda: "nobody_to_stop" not in alarms(one), 30, "the warning to go")
        reasons = {line["why"].split(",")[0] for line in signals(one)}
        check(reasons == {f"job {job}" for job in may}, "the record shows signals for no other job", reasons=reasons)
        for name, witness in spared.items():
            check(witness.end(), f"the job that is {name} has run to its own end")
    finally:
        one.claim(**USUAL)
        check(stranger.end(), "the stranger lived until it left by itself")


# If the scheduler does not end them, somebody else has to.
DEAF = []


def deaf(one):
    """A GPU job, so to speak, that takes no notice of a request to end."""
    job = one.submit(one.fake_task, "--ignore-term", "--seconds", 600, mb=50, gpu=True)
    one.wait_for(job, "running")
    who = command_of(one, job)
    # Until its first line is run it would still take notice.
    time.sleep(0.5)
    DEAF.append(who)
    return job, who


def stubborn(one, check):
    """A GPU job that ignores the request to end is not killed. After a minute
    there is a warning, and no GPU job starts any more, but others do."""
    job, who = deaf(one)
    begun = time.time()
    one.ask("cancel", job)
    seen, gpu, others = [], None, []
    while (now := time.time() - begun) < 305:
        one.folder.still_allowed()
        seen.append((round(now, 1), one.status(job)["state"], there(who), "stuck" in alarms(one, job)))
        if now > 70 and not gpu:
            gpu = one.submit(one.fake_task, "--seconds", 1, mb=50, gpu=True)
        if gpu and len(others) < 3 and now > 80 + 90 * len(others):
            others.append(one.submit(one.fake_task, "--seconds", 1, mb=50))
        if gpu and one.status(gpu)["state"] != "queued":
            check(False, "no other GPU job starts", after=now, answer=one.status(gpu))
            break
        if not there(who):  # nothing more to learn
            break
        time.sleep(1)
    check({state for _, state, _, _ in seen} == {"stopping"}, "for five minutes it is said to be stopping",
          states=sorted({state for _, state, _, _ in seen}))
    check(all(alive for _, _, alive, _ in seen) and seen[-1][0] > 300, "and it is alive", last=seen[-1])
    warned = [at for at, _, _, alarm in seen if alarm]
    first = warned[0] if warned else None
    check(first and 59 <= first <= 64, "the warning comes after a minute", first=first)
    check(warned == [at for at, *_ in seen if first and at >= first], "and stays", seen=seen)
    answer = one.status(gpu)
    check(answer["state"] == "queued", "no other GPU job starts", reason=answer["reason"])
    states = [one.ask("wait", other, "--timeout", 20)[1].get("state") for other in others]
    check(states == ["succeeded"] * 3, "jobs without the GPU do", states=states)
    sent = signals(one, job)
    check(sent and {line["signal"] for line in sent} == {signal.SIGTERM}, "it has only been asked", sent=sent)

    begun = time.time()
    one.ask("cancel", job, "--force")
    lab.wait_until(lambda: not there(who), 15, "it to be gone")
    took = time.time() - begun
    check(took < 10, "with `--force` it is gone within ten seconds", seconds=took)
    check(one.wait_for(job, "cancelled")["attempt"] == 1, "and it is said to be cancelled")
    check(one.ask("wait", gpu, "--timeout", 30)[0] == 0 and not alarms(one), "the other GPU job runs now", alarms=alarms(one))
    one.notes.say(f"  stubborn: a warning after {first} s, still there after {seen[-1][0]:.0f} s; "
                  f"with force gone after {took:.1f} s")


def forced(one, check):
    """The scheduler is ended just after it was told to use force, or while it
    is being told, or together with the supervisor. The next one goes on."""
    took = []
    for how in ("told", "told", "told, without a supervisor", 0.0, 0.01, 0.03):
        one.folder.still_allowed()
        job, who = deaf(one)
        old, supervisor = one.daemon(), one.supervisor(job, 1)
        asking = subprocess.Popen([one.program, "cancel", "--json", "--force", str(job)], env=one.env, cwd=one.path,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if isinstance(how, str):
            asking.wait(10)
        else:
            time.sleep(how)
        begun = time.time()
        check(one.folder.signal(old, signal.SIGKILL, "scheduler that was told to use force"), "it is ended", how=how)
        if how == "told, without a supervisor":
            one.folder.signal(supervisor, signal.SIGKILL, "supervisor of a job that is to be ended by force")
        out, err = asking.communicate(timeout=60)
        one.answering(other_than=old)
        back = time.time() - begun
        one.notes("told", how=how, code=asking.returncode, out=out, err=err, back=back, alive=there(who))
        if asking.returncode != 0:
            # Then it says so, and whoever has asked has to ask again.
            check(not isinstance(how, str), "it had been told", out=out, err=err)
            one.ask("cancel", job, "--force")
        while (state := one.status(job)["state"]) == "stopping" and time.time() - begun < 60:
            time.sleep(0.1)
        gone = not there(who)
        took.append(time.time() - begun)
        check((state, gone) == ("cancelled", True), "the next scheduler ends it", how=how, state=state, gone=gone)
        check(took[-1] < back + 15, "and in time", how=how, seconds=took[-1], back=back)
        check(one.status(job)["attempt"] == 1, "it does not run again", how=how)
        kills = [line["signal"] for line in signals(one, job)].count(signal.SIGKILL)
        check(kills >= 1, "it has really taken force", how=how, kills=kills)
    one.notes.say(f"  forced: gone after the scheduler was ended: {lab.Series(took)}")


def two(one, check):
    """Two GPU jobs do not notice that the scheduler is ended, and still count.
    With a limit of one from now on, both go on, and the next waits for both."""
    pair = [Witness(one, name, mb=50, gpu=True) for name in ("first", "second")]
    marks = one.path / "third"
    third = one.submit(one.fake_task, "--seconds", 2, "--evidence", marks, mb=50, gpu=True)

    def for_a_while(running, when, seconds=6):
        """Asked again and again, from the first moment on."""
        until = time.time() + seconds
        while time.time() < until:
            fine = all(witness.untouched() for witness in running)
            answer = one.status(third)
            if not check(fine and answer["state"] == "queued" and not marks.exists(),
                         f"{when}: whoever runs goes on, and the next one waits", third=answer,
                         running=[one.status(witness.job) for witness in running]):
                return
            time.sleep(0.2)

    for_a_while(pair, "at first")
    crash(one, "scheduler while two GPU jobs run")
    for_a_while(pair, "after a crash")
    check("GPU" in one.status(third)["reason"], "and it says why", reason=one.status(third)["reason"])
    one.configure("gpu_slots = 1")
    check(one.ask("machine")[1]["gpu"]["slots"] == 1, "only one may run from now on")
    for_a_while(pair, "with a limit of one")
    crash(one, "scheduler with more GPU jobs than there may be")
    for_a_while(pair, "after another crash")
    check(pair[0].end(), "the first has run to its own end")
    for_a_while(pair[1:], "with one of them left", seconds=10)
    before = time.time()
    check(pair[1].end(), "the second has run to its own end")
    check(one.ask("wait", third, "--timeout", 40)[0] == 0, "then the third runs")
    start = int(marks.read_text().split()[0]) / 1000
    check(start >= before, "and not before both have ended", seconds=start - before)
    check(not signals(one), "all this without a single signal", signals=signals(one))
    one.notes.say(f"  two: both ran on after two crashes; the third began {start - before:.1f} s after the last was told to leave")


def record(notes):
    """Going through the signals afterwards notices every kind of wrong one."""
    ours, runs = {100}, {110: ("a", "job 1, run 1"), 120: ("a", "job 2, run 1"), 130: ("b", "job 1, run 1")}
    usual = {"sent": True, "lab": "a", "why": "job 1, run 1", "unique": 111, "parent": 110}
    cases = {
        "the supervisor": ({"unique": 110, "parent": 100}, None),
        "its child": ({}, None),
        "one that we have started, signalled by us": ({"unique": 100, "parent": 1, "lab": None, "why": "a test"}, None),
        "a grandchild whose creator was signalled as well": ({"unique": 112, "parent": 111}, None),
        "a stranger": ({"unique": 90, "parent": 1}, "it was there before we started anything"),
        "a young stranger": ({"unique": 140, "parent": 5}, "nobody knows where it came from"),
        "one without a creator": ({"unique": 141, "parent": None}, "nobody knows where it came from"),
        "one whose creator has ended": ({"unique": 114, "parent": 1, "came_from": [110, 113]}, None),
        "the same without a proof": ({"unique": 114, "parent": 1}, "nobody knows where it came from"),
        "a proof that begins with a stranger": ({"unique": 114, "parent": 1, "came_from": [97, 98]}, "nobody knows where it came from"),
        "a proof that says something else than macOS": ({"unique": 114, "came_from": [110, 113]}, "its record contradicts itself"),
        "one of another job whose creator has ended": ({"unique": 121, "parent": 1, "came_from": [120]}, "it belongs to job 2, run 1 of a"),
        "one that is to be left alone, even as a child": ({"unique": 150}, "it must be left alone"),
        "the child of another job": ({"unique": 121, "parent": 120}, "it belongs to job 2, run 1 of a"),
        "the same job of another scheduler": ({"unique": 131, "parent": 130}, "it belongs to job 1, run 1 of b"),
        "a stranger, but nothing was sent": ({"unique": 90, "parent": 1, "sent": False}, None),
    }
    for name, (changes, expected) in cases.items():
        lines = [usual, {**usual, **changes}]
        wrong = [line["wrong_because"] for line in lab.misdirected(lines, ours, runs, {150: 7}, since=95)]
        notes.check(wrong == ([expected] if expected else []), f"record: {name}", wrong=wrong, expected=expected)
    notes.say(f"passed  record: {' '.join(record.__doc__.split())}" if not notes.failures else "FAILED  record")


PARTS = {part.__name__: part for part in (largest, stubborn, forced, two)}


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    chosen = args[:also] or [*PARTS, "record"]
    notes = lab.Notes("wrong_ones")
    if "record" in chosen:
        record(notes)
    folder = lab.Folder(notes, others=map(int, args[also + 1:]))
    try:
        labs = {name: folder.add(lab.SmallMachine(folder, name)) for name in chosen if name in PARTS}
        folder.watch()

        def run(name):
            failures, begun, one = [], time.time(), labs[name]

            def check(passed, what, **values):
                if not notes.check(passed, f"{name}: {what}", **values):
                    failures.append(what)
                return passed

            try:
                one.register()
                PARTS[name](one, check)
            except (lab.Gone, TimeoutError, RuntimeError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
                check(False, f"came to its end: {error!r}", list=one.ask("list")[1], machine=one.ask("machine")[1])
                for job in [j["job"] for part in ("queued", "running") for j in one.ask("list")[1].get(part, [])]:
                    one.ask("cancel", job, "--force")
                    one.ask("wait", job, "--timeout", 30)
            what = " ".join(PARTS[name].__doc__.split())
            notes.say(f"{'FAILED' if failures else 'passed'}  {name}: {what}  [{time.time() - begun:.0f} s]")

        threads = [threading.Thread(target=run, args=(name,)) for name in labs]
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
        for who in filter(there, DEAF):
            folder.remember(**who)
            folder.signal(who, signal.SIGKILL, "left over, and it does not listen")
        folder.clean_up()
    return lab.finish(notes, "wrong_ones")


if __name__ == "__main__":
    sys.exit(main())
