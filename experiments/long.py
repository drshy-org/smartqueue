"""Hours of small jobs, with the scheduler ended by force again and again.

    long.py [--hours H] [--also PID...]

Two questions. Is any job lost or run twice, whatever the scheduler is doing
when it is ended? And does anything grow for ever?

A new job comes every few seconds, for H hours (3 if nothing is said). Most are
a shell that adds a line to a file every half second, so that a gap, a second
copy or a run that began again would show there. Some fail, some have children,
some write a lot, some say that they use the GPU, some are cancelled, some are
handed in twice, and somebody waits for some of them.

There are six moments in which it could go wrong, see MOMENTS. Each has to be
met 20 times. To know which one it is, the scheduler is first halted, then its
ledger is read, and then it is ended with SIGKILL. It cannot tell the difference.
If the moment that was wanted has passed already, it goes on and is halted once
more. After that it is still ended now and then, whatever it does, and so is a
supervisor. Every other hour nobody disturbs it, so that whatever grows can be
seen growing. Now and then memory runs out on the pretended machine, and a job
has to go.

With SIGTERM it takes no new jobs, and comes to its end as usual.

Each job is looked at when it has ended, and once more at the end, together with
the ledger. Once a minute the memory of the scheduler is written down, and how
much is on the disk.

All of it takes less than 1 GB of memory. If the real machine has less than
16 GB to spare or macOS reports pressure, nothing new is handed in and what runs
is cancelled, until there has been room for a minute. If the guard has to end
everything because it gets worse, that counts as one more crash: nothing may be
lost or run twice after that either.
"""

import collections
import json
import os
import random
import signal
import sqlite3
import subprocess
import sys
import threading
import time

import lab
from recovery import BEATS

HOUR = 3600
MOMENTS = {
    "handed in": "somebody has asked for a job, and got no answer yet",
    "waiting": "a job waits for its turn",
    "let in": "a job is about to start: that is in the ledger, but it does not run yet",
    "running": "a job runs",
    "stopped": "a job has been asked to stop, and is not gone yet",
    "result": "a job has ended and its result is there, but the ledger does not know",
}
ENOUGH_TIMES = 20
ENOUGH_MB, PLENTY_MB = 16 * 1024, 18 * 1024
USUAL, SHORT = {"outside_mb": 640, "pressure": 1}, {"outside_mb": 3700, "pressure": 2}
SETTINGS = """calm_before_rerun = "5s"
calm_before_rerun_second = "10s"
log_max = "2 MB"
log_total = "100 MB"
"""
# The same beats, and next to them three children that would run on for minutes.
FAMILY = "for i in 1 2 3; do /bin/sleep 300 & done; " + BEATS
# The same, and in the end 4 MB of output. Only half of that may be kept.
LOUD = "/usr/bin/yes 'all work and no play' | /usr/bin/head -c 4000000; " + BEATS
DEAF = "trap '' TERM; " + BEATS


class Job:
    """What was asked for, and what is known about it."""

    def __init__(self, one, number, dice):
        self.one, self.request = one, f"long-{number}"
        self.marks = one.path / "marks" / str(number)
        self.kind = dice.choices(
            ["short", "fails", "medium", "family", "loud", "gpu", "cancelled", "deaf", "protected"],
            [30, 10, 20, 8, 4, 8, 10, 2, 8])[0]
        self.code = dice.choice([1, 7, 130]) if self.kind == "fails" else 0
        most = {"short": 6, "fails": 6, "loud": 6, "cancelled": 400, "deaf": 60}.get(self.kind, 120)
        self.beats = most if self.kind in ("cancelled", "deaf") else dice.randint(1, most)
        self.can_stop, self.gpu = self.kind != "protected", self.kind == "gpu"
        # They use next to nothing. What they ask for makes others wait.
        self.mb = dice.choice([20, 20, 50, 200, 600, 1200])
        self.cancel_after = dice.uniform(0, 40) if self.kind in ("cancelled", "deaf") else None
        self.force = dice.random() < 0.3
        self.twice = dice.random() < 0.05
        self.waited = dice.random() < 0.1
        self.id, self.handed_in, self.told = None, None, None
        # Each time it was asked for without an answer: begun, over, what came back.
        self.unheard = []
        # What was done to it from outside.
        self.cancelled = self.cancel_heard = self.supervisor_ended = self.may_be_cut_off = False
        self.start_cut_off = False

    def submit(self):
        script = {"family": FAMILY, "loud": LOUD, "deaf": DEAF}.get(self.kind, BEATS)
        command = ["/bin/sh", "-c", script, "x", str(self.marks), str(self.beats), str(self.code)]

        def once():
            begun = time.time()
            code, answer = self.one.try_submit(*command, mb=self.mb, can_stop=self.can_stop, gpu=self.gpu,
                                               options=["--request-id", self.request])
            if code == 0:
                return answer["job"]
            self.unheard.append((begun, time.time(), answer.get("message", "")))
            if answer.get("code") not in AWAY:
                raise RuntimeError(f"{self.request} is refused: {answer}")
            return None

        self.id = lab.wait_until(once, 120, "a job to be taken", every=0.2)
        self.handed_in = time.time()

    def got_no_answer(self, halted):
        """It had begun to ask before the scheduler was halted, and was cut off.
        Whoever comes too late does not even get a connection."""
        nobody_there = ("refused", "No such file")
        return any(begun + 0.004 < halted < over and not any(text in said for text in nobody_there)
                   for begun, over, said in self.unheard)

    def lines(self):
        """(run, beat) in the order in which they were written."""
        if not self.marks.exists():
            return []
        lines = [line.split() for line in self.marks.read_text().splitlines()]
        return [(int(marker.rsplit(":", 1)[1]), int(beat)) for marker, beat in lines]

    def wrong(self, answer):
        """What does not fit together, if anything."""
        state, lines, last = answer["state"], self.lines(), answer["attempt"]
        ran = collections.defaultdict(list)
        newest = 0
        for run, beat in lines:
            if run < newest:
                return "an older run went on next to a newer one"
            newest = run
            ran[run].append(beat)
        for run, beats in ran.items():
            if beats != list(range(1, len(beats) + 1)):
                return f"run {run} has a gap, or there were two of it"
        whole = len(ran[last]) == self.beats
        if state in ("succeeded", "failed"):
            fine = whole and answer.get("exit_code") == self.code and (state == "failed") == (self.code != 0)
            if not fine:
                return "it is said to have ended by itself, and that is not what happened"
        elif state == "cancelled":
            if not self.cancelled:
                return "nobody has cancelled it"
        elif state == "interrupted":
            if not (self.supervisor_ended or self.may_be_cut_off):
                return "nobody has interrupted it"
        elif state == "gave_up":
            if answer["memory_stops"] < 3:
                return "it was given up too early"
        else:
            return f"it should have ended, and is {state}"
        known = self.supervisor_ended or self.may_be_cut_off or answer["memory_stops"]
        never_began = self.start_cut_off and all(run == last for run in ran)
        if last > 1 and not known and not never_began:
            return "it ran again for no reason"
        if self.told is not None and self.told[1] and self.told[1] != state:
            return f"whoever has waited was told {self.told}"
        return None


# The scheduler is away for a moment. Whoever asks again gets an answer.
AWAY = ("daemon_down", "starting", "cannot_save", "disk_slow", "no_answer")


class Night:
    def __init__(self, one, hours):
        self.one, self.notes, self.hours = one, one.notes, hours
        self.dice = random.Random()
        self.jobs, self.open, self.count = {}, {}, 0
        self.tally = collections.Counter()
        self.waiting, self.faults, self.asking = [], [], {}
        self.series = []
        self.counting = threading.Lock()
        # How often each moment was met, and which jobs were in it.
        self.met, self.hit = collections.Counter(), collections.defaultdict(set)
        self.asked_to_end = self.crashing = False
        self.begun = time.time()

    def check(self, passed, what, **values):
        if not passed:
            self.faults.append(what)
        return self.notes.check(passed, what, **values)

    # What happens to the jobs.

    def hand_in(self, **facts):
        with self.counting:
            self.count += 1
            job = Job(self.one, self.count, self.dice)
        for name, value in facts.items():
            setattr(job, name, value)
        self.asking[job.request] = job
        job.submit()
        del self.asking[job.request]
        self.check(job.id not in self.jobs, "no number is given out twice", job=job.id)
        self.jobs[job.id] = self.open[job.id] = job
        self.tally[job.kind] += 1
        if job.twice:
            first = job.id
            job.submit()
            self.check(job.id == first, "the same request is the same job", first=first, second=job.id)
        if job.waited:
            thread = threading.Thread(target=self.wait_for, args=(job,), daemon=True)
            thread.start()
            self.waiting.append(thread)
        return job

    def wait_for(self, job):
        """As somebody would who does not know what goes on here."""
        code, answer = self.one.ask("wait", job.id)
        job.told = (code, answer.get("state"))
        if answer.get("state") is None:
            self.notes("not_told", job=job.id, code=code, answer=answer)

    def cancel(self, job):
        """If nobody is there to hear it, it is tried again."""
        job.cancelled = True
        code, answer = self.one.ask("cancel", job.id, *(["--force"] if job.force else []))
        job.cancel_heard = code == 0 or answer.get("code") not in AWAY

    def cancel_some(self):
        for job in list(self.open.values()):
            due = job.cancel_after is not None and time.time() - job.handed_in > job.cancel_after
            if (due or job.cancelled) and not job.cancel_heard:
                self.cancel(job)

    def look_after(self):
        """Whatever has ended is compared with what it has done."""
        code, answer = self.one.ask("list")
        if code != 0:
            return
        there = {str(job["job"]) for part in ("queued", "running") for job in answer.get(part, [])}
        for number, job in list(self.open.items()):
            if str(number) in there:
                continue
            answer = self.one.status(number)
            if not answer.get("finished"):
                continue
            del self.open[number]
            wrong = job.wrong(answer)
            self.tally[f"ended: {answer['state']}"] += 1
            self.tally["runs"] += answer["attempt"]
            self.tally["stopped for memory"] += answer["memory_stops"]
            if wrong:
                self.check(False, wrong, kind=job.kind, answer=answer, lines=job.lines(), told=job.told)
            else:
                self.tally["as it should be"] += 1
            for paper in (self.one.home / "jobs" / str(number)).glob("attempt-*.start.json"):
                self.remember_run(number, paper)
            job.marks.unlink(missing_ok=True)

    def remember_run(self, number, paper):
        run = paper.name.split(".")[0].split("-")[1]
        try:
            self.one.runs[lab.sealed(paper)["supervisor"]["unique"]] = f"job {number}, run {run}"
        except (OSError, ValueError, KeyError, TypeError):
            pass

    # What goes wrong.

    def crash(self):
        """The scheduler is ended. Everything else goes on meanwhile: jobs are
        handed in, looked at and cancelled."""
        try:
            self.end_scheduler()
        except (TimeoutError, OSError, RuntimeError, sqlite3.Error) as error:
            if not self.ended_by_guard():
                self.check(False, f"the scheduler can be ended and comes back: {error!r}")
        finally:
            self.crashing = False

    def end_scheduler(self):
        who, signal_it = self.one.daemon(), self.one.folder.signal
        if not who:
            return
        aim = min(MOMENTS, key=lambda moment: self.met[moment])
        if self.met[aim] >= ENOUGH_TIMES:
            aim = None
            time.sleep(self.dice.uniform(0, 3))
        for turn in range(12):
            if aim:
                self.bring_about(aim)
            halted = time.time()
            if self.ended_by_guard() or not signal_it(who, signal.SIGSTOP, "the scheduler, to see what it is doing"):
                return
            try:
                seen = self.what_is_going_on()
            except sqlite3.Error as error:
                self.notes("not_seen", error=repr(error))
                seen = {moment: [] for moment in MOMENTS}
            if not aim or seen[aim] or turn == 11:
                break
            signal_it(who, signal.SIGCONT, "the scheduler, because that moment has passed")
            time.sleep(0.2)
        for job in seen["let in"]:
            if job in self.jobs:
                self.jobs[job].start_cut_off = True
        if not signal_it(who, signal.SIGKILL, "the scheduler, at a moment that is known"):
            return
        begun = time.time()
        self.tally["scheduler ended"] += 1
        # Only now it is certain who has got no answer.
        time.sleep(0.5)
        seen["handed in"] = [job.request for job in seen["handed in"] if job.got_no_answer(halted)]
        for moment, jobs in seen.items():
            self.met[moment] += bool(jobs)
            self.hit[moment].update(jobs)
        self.one.answering(other_than=who, limit=60)
        self.notes("crash", aim=aim, tried=turn + 1, seen=seen, back_after=round(time.time() - begun, 2))

    def bring_about(self, moment):
        """Returns when it should be there. That is looked at afterwards."""
        poll = lambda check: self.poll(check, 5)
        behind = lambda work, *args, **facts: threading.Thread(target=work, args=args, kwargs=facts, daemon=True).start()
        quick = {"kind": "short", "code": 0, "mb": 20, "cancel_after": None, "twice": False, "waited": False}
        if moment == "handed in":
            behind(self.hand_in, **quick, beats=2)
            time.sleep(self.dice.uniform(0.004, 0.014))
        elif moment == "waiting":
            for _ in range(4):
                behind(self.hand_in, **{**quick, "mb": 1200}, beats=10)
            poll(lambda: self.in_ledger("j.state = 'queued'"))
        elif moment == "let in":
            behind(self.hand_in, **quick, beats=2)
            poll(lambda: self.in_ledger("a.phase = 'starting'"))
        elif moment == "running":
            poll(lambda: self.in_ledger("a.phase = 'running'"))
        elif moment == "stopped":
            job = self.hand_in(**{**quick, "kind": "cancelled"}, beats=400)
            poll(lambda: self.in_ledger(f"a.phase = 'running' AND j.job_id = {job.id}"))
            time.sleep(0.3)
            behind(self.cancel, job)
            poll(lambda: self.in_ledger("j.state = 'stopping'"))
        elif moment == "result":
            job = self.hand_in(**quick, beats=1)
            poll(self.one.job_file(job.id, "attempt-1.result.json").exists)

    def poll(self, check, limit):
        end = time.time() + limit
        while time.time() < end and not check():
            pass

    def in_ledger(self, what):
        """Read beside the scheduler, without asking it."""
        db = sqlite3.connect(f"file:{self.one.home / 'ledger.db'}?mode=ro", uri=True, timeout=1)
        try:
            return db.execute("SELECT j.job_id, j.state, a.phase, a.n FROM jobs j LEFT JOIN attempts a "
                              "ON a.job_id = j.job_id AND a.n = j.last_attempt "
                              f"WHERE j.state IN ('queued', 'running', 'stopping') AND ({what})").fetchall()
        finally:
            db.close()

    def what_is_going_on(self):
        """While the scheduler is halted: which jobs are in which moment."""
        rows = self.in_ledger("1")
        ended = lambda job, run: self.one.job_file(job, f"attempt-{run}.result.json").exists()
        return {"handed in": list(self.asking.values()),
                "waiting": [job for job, state, phase, _ in rows if state == "queued" and phase != "starting"],
                "let in": [job for job, _, phase, run in rows if phase == "starting" and not ended(job, run)],
                "running": [job for job, state, phase, run in rows
                            if state == "running" and phase == "running" and not ended(job, run)],
                "stopped": [job for job, state, _, _ in rows if state == "stopping"],
                "result": [job for job, state, phase, run in rows
                           if state != "queued" and phase in ("starting", "running") and ended(job, run)]}

    def end_a_supervisor(self):
        """Only the one who looks after a job. It is found, and nothing runs twice."""
        code, answer = self.one.ask("list")
        running = [self.open.get(job["job"]) for job in answer.get("running", [])] if code == 0 else []
        running = [job for job in running if job and not job.cancelled]
        if not running:
            return
        job = self.dice.choice(running)
        answer = self.one.status(job.id)
        paper = self.one.job_file(job.id, f"attempt-{answer.get('attempt')}.start.json")
        if not paper.exists():
            return
        job.supervisor_ended = True
        if self.one.folder.signal(self.one.supervisor(job.id, answer["attempt"]), signal.SIGKILL, "only the supervisor"):
            self.tally["supervisor ended"] += 1

    def memory_runs_out(self):
        """Until one is stopped, or nobody is left who may be."""
        def stops():
            code, answer = self.one.ask("list")
            jobs = [job for part in ("queued", "running") for job in answer.get(part, [])]
            return {job["job"]: job["memory_stops"] + (job["state"] == "stopping") for job in jobs} if code == 0 else {}
        before, begun = stops(), time.time()
        self.one.claim(**SHORT)
        try:
            while time.time() - begun < 30 and not any(times > before.get(job, 0) for job, times in stops().items()):
                time.sleep(0.5)
        finally:
            self.one.claim(**USUAL)
        self.tally["memory ran out"] += 1

    # What is written down.

    def measure(self):
        who = self.one.daemon()
        used = lab.usage(who["pid"]) if who else None
        size = lambda path: sum(f.stat().st_blocks * 512 for f in path.rglob("*") if f.is_file()) / 2**20
        try:
            sizes = {"logs": round(size(self.one.home / "logs"), 2)}
            # What the jobs have written, and what we write down about them.
            output = sum(f.stat().st_blocks * 512 for f in self.one.home.glob("jobs/*/*.log*")) / 2**20
            sizes.update(output=round(output, 1), papers=round(size(self.one.home / "jobs") - output, 2))
            sizes["ledger"] = round(sum(f.stat().st_size for f in self.one.home.glob("ledger.db*")) / 2**20, 2)
        except FileNotFoundError:
            sizes = None  # Something was removed meanwhile. Next time.
        line = {"at": round(time.time() - self.begun), "scheduler": who and who["unique"],
                "up": who and round(time.time() - (lab.started_at(who["pid"]) or time.time())),
                "mb": used and round(used[1], 2), "cpu": used and round(used[0], 3),
                "jobs": len(self.jobs), "open": len(self.open), "sizes": sizes}
        self.series.append(line)
        self.notes("minute", **line)
        self.gather_signals()

    def gather_signals(self):
        """Before the scheduler puts its old lines away. The papers of the runs
        are read when a job has ended."""
        for file in sorted(self.one.home.glob("logs/signals*.jsonl")):
            try:
                self.one.signals.update(dict.fromkeys(file.read_text().splitlines()))
            except (OSError, ValueError) as error:
                self.one.unreadable.append(repr(error))

    # Room for others.

    def room(self):
        """What the guard has read last: available MB, and what macOS says."""
        try:
            with open(self.notes.path.with_suffix(".guard.jsonl"), "rb") as file:
                file.seek(max(0, file.seek(0, os.SEEK_END) - 20_000))
                for line in reversed(file.read().splitlines()):
                    line = json.loads(line)
                    if line.get("memory"):
                        return line["available_mb"], line["memory"]["pressure"]
        except (OSError, ValueError):
            pass
        return 0, 9

    def make_room(self):
        """Others need the machine. Returns once they do no longer."""
        self.tally["made room"] += 1
        begun, quiet_since = time.time(), None
        self.notes("making_room", room=self.room())
        for job in list(self.open.values()):
            if not self.ended_by_guard():
                self.cancel(job)
        while quiet_since is None or time.time() - quiet_since < 60:
            time.sleep(2)
            if self.ended_by_guard():
                self.begin_again()
            available, pressure = self.room()
            fine = available > PLENTY_MB and pressure == 1
            quiet_since = (quiet_since or time.time()) if fine else None
        self.notes("room_again", seconds=round(time.time() - begun))

    def ended_by_guard(self):
        folder = self.one.folder
        return (folder.path / "ended-by-guard").exists() or folder.guard.poll() is not None

    def begin_again(self):
        """The guard has ended everything at once, and does not watch any more."""
        folder = self.one.folder
        folder.guard.wait()
        self.tally["all ended at once"] += 1
        for job in self.open.values():
            job.may_be_cut_off = True
        lab.wait_until(lambda: not folder.survivors() and not self.one.registered(), 60, "all of them to be gone")
        while (reading := machine_room())[0] < PLENTY_MB or reading[1] != 1:
            time.sleep(10)
        (folder.path / "ended-by-guard").unlink(missing_ok=True)
        folder.guard_program.unlink()
        folder.watch("--cap-mb", "1024")
        self.one.register(limit=60)

    # The whole night.

    def live(self):
        one, dice, begun = self.one, self.dice, self.begun
        # Disturbed and undisturbed by turns.
        turn = min(HOUR, self.hours * HOUR / 3)
        due = {"job": 0, "minute": 0, "crash": 60, "supervisor": 100, "memory": 200, "hour": turn}
        signal.signal(signal.SIGTERM, lambda *_: setattr(self, "asked_to_end", True))
        # Every moment is met, or there is something wrong with this experiment.
        missing = lambda: any(self.met[moment] < ENOUGH_TIMES for moment in MOMENTS)
        while not self.asked_to_end and ((now := time.time() - begun) < self.hours * HOUR
                                         or missing() and now < self.hours * HOUR + 1800):
            if self.ended_by_guard():
                self.begin_again()
            available, pressure = self.room()
            if available < ENOUGH_MB or pressure != 1:
                self.make_room()
                continue
            disturbed = int(now / turn) % 2 == 0 or now > self.hours * HOUR
            if now >= due["job"]:
                # Now and then many at once.
                for _ in range(dice.choice([1, 1, 1, 1, 1, 1, 1, 8])):
                    self.hand_in()
                due["job"] = now + dice.uniform(2, 12)
            if now >= due["minute"]:
                self.measure()
                due["minute"] = now + 60
            if now >= due["memory"]:
                self.memory_runs_out()
                due["memory"] = now + dice.uniform(300, 900)
            if disturbed and now >= due["crash"] and not self.crashing:
                self.crashing = True
                threading.Thread(target=self.crash, daemon=True).start()
                # launchd only starts it again at once if it was there for ten seconds.
                due["crash"] = now + (dice.uniform(12, 30) if missing() else dice.uniform(120, 480))
            if disturbed and now >= due["supervisor"]:
                self.end_a_supervisor()
                due["supervisor"] = now + dice.uniform(300, 900)
            if now >= due["hour"]:
                self.say_how_it_goes(f"after {now / HOUR:.1f} h")
                due["hour"] += turn
            self.cancel_some()
            self.look_after()
            time.sleep(0.5)

    def say_how_it_goes(self, when):
        last = next((line for line in reversed(self.series) if line["mb"]), {})
        self.notes.say(f"  {when}: {len(self.jobs)} jobs, {self.tally['as it should be']} looked at and as they should be, "
                       f"{len(self.faults)} not; the scheduler was ended {self.tally['scheduler ended']} times and has "
                       f"{last.get('mb')} MB; on the disk: {last.get('sizes')}")

    def at_last(self):
        """All that is left ends, and then the ledger is compared with what we know."""
        lab.wait_until(lambda: not self.crashing, 120, "the scheduler to be back")
        self.one.claim(**USUAL)

        def all_over():
            self.cancel_some()
            self.look_after()
            return not self.open
        try:
            lab.wait_until(all_over, 900, "all jobs to end", every=2)
        except TimeoutError:
            pass
        self.check(not self.open, "every job has ended", left={n: self.one.status(n) for n in self.open})
        for thread in self.waiting:
            thread.join(timeout=60)
        waited = [job for job in self.jobs.values() if job.waited]
        untold = [job.id for job in waited if job.told is None or job.told[1] is None]
        self.notes("waited", jobs=len(waited), untold=untold)
        # Whoever asks was ended by the guard as well. Otherwise there is an answer.
        self.check(not [n for n in untold if not self.jobs[n].may_be_cut_off], "whoever has waited was told how it ended",
                   untold=untold)
        self.measure()
        totals = self.one.ask("list")[1]["totals"]
        db = sqlite3.connect(f"file:{self.one.home / 'ledger.db'}?mode=ro", uri=True)
        with db:
            written = dict(db.execute("SELECT request_id, job_id FROM jobs").fetchall())
            whole = db.execute("PRAGMA integrity_check").fetchone()[0]
        db.close()
        known = {job.request: int(job.id) for job in self.jobs.values()}
        self.check(written == known, "the ledger has every job that was taken, and no other",
                   missing=sorted(known.keys() - written.keys()), others=sorted(written.keys() - known.keys()))
        self.check(whole == "ok", "the ledger is whole", said=whole)
        self.check(sum(totals.values()) == len(known), "and that is what the scheduler says", totals=totals)
        self.check(self.tally["as it should be"] == len(known), "every job did what it should, and only once",
                   jobs=len(known), tally=self.tally)
        times = {moment: self.met[moment] for moment in MOMENTS}
        self.notes("results", ended_while=times, jobs_in_it={moment: len(self.hit[moment]) for moment in MOMENTS})
        self.notes.say(f"  the scheduler was ended while: {times}")
        if not self.asked_to_end:
            self.check(all(count >= ENOUGH_TIMES for count in times.values()), "each moment was met often enough", met=times)
        self.growth()

    def growth(self):
        """Does one scheduler that nobody disturbs need more and more?"""
        lives = collections.defaultdict(list)
        for line in self.series:
            if line["mb"] and line["up"] > 60:
                lives[line["scheduler"]].append(line)
        most = max((line["mb"] for line in self.series if line["mb"]), default=0)
        largest = lambda name: max((line["sizes"][name] for line in self.series if line["sizes"]), default=0)
        longest = max(lives.values(), key=len, default=[])
        sized = [line for line in self.series if line["sizes"]]
        first, last = sized[len(sized) // 4], sized[-1]
        each = lambda name: round((last["sizes"][name] - first["sizes"][name]) * 1024
                                  / max(1, last["jobs"] - first["jobs"]), 1)
        results = {"most_mb": most, "most_output_mb": largest("output"), "most_logs_mb": largest("logs"),
                   "papers_kb_each_job": each("papers"), "ledger_kb_each_job": each("ledger")}
        if len(longest) >= 20:
            quarter = len(longest) // 4
            middle = lambda lines: sorted(line["mb"] for line in lines)[len(lines) // 2]
            early, late = middle(longest[:quarter]), middle(longest[-quarter:])
            results.update(longest_life_minutes=len(longest), early_mb=early, late_mb=late)
            self.check(late < early + 5, "a scheduler that runs for long does not grow", early=early, late=late)
        self.check(most < 100, "it never takes 100 MB", most=most)
        # Each job may keep 2 MB, all together 100 MB, and it is only looked
        # at now and then.
        self.check(largest("output") < 150, "what is kept of the output stays below its limit", most=largest("output"))
        # That stays until the job is deleted after a month, so it has to be small.
        self.check(each("papers") < 60, "what is written down about a job is small", kb=each("papers"))
        self.notes("results", jobs=len(self.jobs), **results, **{k.replace(" ", "_"): v for k, v in self.tally.items()})
        self.notes.say(f"  the scheduler took at most {most} MB; {results}")


def machine_room():
    """As the guard counts it, while there is no guard."""
    number = lambda name: int(lab.output("/usr/sbin/sysctl", "-n", name))
    pages = sum(map(number, ("vm.page_free_count", "vm.page_purgeable_count", "vm.page_pageable_external_count")))
    return pages * number("vm.pagesize") / 2**20, number("kern.memorystatus_vm_pressure_level")


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    hours = float(args[1]) if args[:also] and args[0] == "--hours" else 3
    notes = lab.Notes("long")
    folder = lab.Folder(notes, others=map(int, args[also + 1:]))
    try:
        one = folder.add(lab.SmallMachine(folder, "long", SETTINGS))
        (one.path / "marks").mkdir()
        folder.watch("--cap-mb", "1024")
        one.register()
        night = Night(one, hours)
        try:
            night.live()
            night.at_last()
        except (lab.Gone, TimeoutError, RuntimeError, KeyError, OSError, sqlite3.Error, subprocess.SubprocessError) as error:
            notes.check(False, f"came to its end: {error!r}", machine=one.ask("machine")[1])
        night.say_how_it_goes("at the end")
        notes.say(f"  {dict(night.tally)}")
    finally:
        folder.clean_up()
    return lab.finish(notes, "long")


if __name__ == "__main__":
    sys.exit(main())
