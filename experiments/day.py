"""What `long` does, and everything else that a day of work brings.

    day.py --older FOLDER [--hours H]

Three hours like those of `long.py`, with small jobs, on a pretended machine and
with the scheduler ended by force again and again. Besides,

- a third of the jobs take a share of something of which there is 100, and have
  a kind;
- a quarter get another level right after they were handed in;
- 4 of 10 that have failed are run again with `retry`;
- in the end an older version takes over while jobs run and wait, and then the
  newer one again. FOLDER has the release programs of the older version.

Each job is looked at when it has ended, and once more at the end, as in `long`.
One that was run again has to have run once more, and from beginning to end.

Whether more shares were in use than there are is read from the ledger. It says
that a job has ended a few milliseconds after the last process of it has gone,
and by then the next one may have begun. So this only counts what overlaps by
more than `LATE_MS`. `two.py` asks the jobs themselves.

It ends early if there is less than 60 GB of room on the disk.
"""

import collections
import json
import os
import pathlib
import shutil
import sqlite3
import subprocess
import sys
import threading
import time

import lab
import long

LICENSES = 100
LATE_MS = 100
DISK_GB = 60
SETTINGS = long.SETTINGS + f"[shares]\nlicense = {LICENSES}\n"


def disk_gb():
    disk = os.statvfs(pathlib.Path.home())
    return disk.f_bavail * disk.f_frsize / 2**30


def most_in_use(runs, late_ms):
    """`runs` are (share, start, end) in milliseconds. Each end may be that late."""
    steps = [(max(start, end - late_ms), 0, -share) for share, start, end in runs]
    steps += [(start, 1, share) for share, start, _ in runs]
    now = most = 0
    for _, _, step in sorted(steps):
        now += step
        most = max(most, now)
    return most


class Machine(lab.SmallMachine):
    """Hands on what else was said about a job, and can run another version."""

    def __init__(self, folder, name, config):
        self.extra = {}
        super().__init__(folder, name, config)

    def try_submit(self, *command, options=(), **facts):
        request = options[list(options).index("--request-id") + 1]
        return super().try_submit(*command, options=[*options, *self.extra.get(request, ())], **facts)

    def change(self, folder):
        """Returns which version answers then."""
        self.unregister()
        new = self.path / "new"
        shutil.copy2(folder / "pretend", new)
        new.replace(self.program)
        # Just after it has forgotten a job, launchd may refuse it.
        lab.wait_until(lambda: lab.launchctl("bootstrap", self.label, self.plist).returncode == 0,
                       10, "launchd to take it again", every=0.4)
        self.answering(limit=60)
        return self.ask("machine")[1].get("version")


class Day(long.Night):
    def __init__(self, one, hours, older):
        super().__init__(one, hours)
        self.older = older
        # Failed and to be run again; and run again, with the run that had failed.
        self.to_retry, self.retried = collections.deque(), {}
        # One at a time, or a job could get the shares of another.
        self.one_by_one = threading.Lock()

    def hand_in(self, **facts):
        with self.one_by_one:
            if self.dice.random() < 0.3:
                share = self.dice.choice([30, 40, 50, 100])
                self.one.extra[f"long-{self.count + 1}"] = ["--share", f"license={share}", "--kind", self.dice.choice("abc")]
            job = super().hand_in(**facts)
        if self.dice.random() < 0.25:
            self.change_level(job)
        return job

    def change_level(self, job):
        level = self.dice.choice(["urgent", "high", "normal", "low"])
        code, answer = self.one.ask("level", job.id, level)
        if code != 0:
            self.tally[f"level not changed: {answer.get('code')}"] += 1
            return
        self.tally["level changed"] += 1
        now = self.one.status(job.id)
        if now.get("state") == "queued":
            self.check(now.get("level") == level, "the level is what was asked for", job=job.id, level=level, answer=now)

    def look_after(self):
        before = dict(self.open)
        super().look_after()
        for number, job in before.items():
            if number not in self.open and job.kind == "fails" and not job.cancelled and self.dice.random() < 0.4:
                self.to_retry.append(job)
        for _ in range(len(self.to_retry)):
            self.retry(self.to_retry.popleft())
        for number in list(self.retried):
            self.look_at_retried(number)
        if disk_gb() < DISK_GB and not self.asked_to_end:
            self.tally["ended early, little room on the disk"] += 1
            self.asked_to_end = True

    def retry(self, job):
        now = self.one.status(job.id)
        if "state" not in now:
            self.to_retry.append(job)
        elif now["state"] == "failed":
            code, answer = self.one.ask("retry", job.id, "--seen", now["attempt"])
            if code != 0 and answer.get("code") not in long.AWAY:
                self.check(False, "a failed job can be run again", answer=answer)
                return
            # Without an answer it may have been taken all the same.
            later = now if code == 0 else self.one.status(job.id)
            if code == 0 or later.get("state") not in ("failed", None):
                self.retried[job.id] = job, now["attempt"]
                self.tally["retried"] += 1
            else:
                self.to_retry.append(job)

    def look_at_retried(self, number):
        job, before = self.retried[number]
        now = self.one.status(number)
        if not now.get("finished") or now["attempt"] == before:
            return
        del self.retried[number]
        lines = job.lines()
        last = [beat for run, beat in lines if run == now["attempt"]]
        whole = now["state"] == "failed" and now.get("exit_code") == job.code and last == list(range(1, job.beats + 1))
        fine = (whole or now["memory_stops"] or job.supervisor_ended) and all(run > before for run, _ in lines)
        if not fine:
            self.check(False, "a job that is run again runs once more, from beginning to end", before=before, answer=now, lines=lines)
        self.tally["retried, as it should be"] += bool(fine)
        job.marks.unlink(missing_ok=True)

    def at_last(self):
        def none_left():
            self.look_after()
            return not self.retried and not self.to_retry
        lab.wait_until(none_left, 600, "the jobs that were run again", every=2)
        lab.wait_until(lambda: not self.crashing, 120, "the scheduler to be back")
        newer = self.one.folder.path / "bin"
        for name, folder in (("older", self.older), ("newer", newer)):
            self.take_over(name, folder)
        super().at_last()
        self.look_at_shares()

    def take_over(self, name, folder):
        """Another version comes while jobs run and wait."""
        for _ in range(12):
            self.hand_in(kind="medium", code=0, cancel_after=None, twice=False, waited=True, can_stop=True, gpu=False,
                         mb=self.dice.choice([20, 600, 1200]), beats=self.dice.randint(4, 60))
        before = {number: self.one.status(number) for number in list(self.open)}
        version = self.one.change(folder)
        self.notes("change", to=name, version=version)
        after = {number: self.one.status(number) for number in before}
        back = [number for number, was in before.items()
                if after[number].get("attempt", 0) < was.get("attempt", 0)
                or was.get("state") in ("running", "stopping") and after[number].get("state") == "queued"
                and not after[number]["memory_stops"]]
        self.check(not back, "no job has gone back because of the change", to=name, jobs=back)
        totals = self.one.ask("list")[1]["totals"]
        self.check(sum(totals.values()) == len(self.jobs), "the other version knows all jobs", to=name, totals=totals)
        time.sleep(15)

    def look_at_shares(self):
        db = sqlite3.connect(f"file:{self.one.home / 'ledger.db'}?mode=ro", uri=True)
        rows = db.execute("SELECT j.shares, a.started_at, a.ended_at FROM attempts a JOIN jobs j USING (job_id) "
                          "WHERE a.started_at NOT NULL AND a.ended_at NOT NULL AND j.shares LIKE '%license%'").fetchall()
        db.close()
        runs = [(json.loads(shares)["license"], start, end) for shares, start, end in rows]
        most = most_in_use(runs, LATE_MS)
        self.notes("results", runs_with_shares=len(runs), most_shares_in_use=most, most_as_the_ledger_has_it=most_in_use(runs, 0))
        self.check(0 < most <= LICENSES, "never more shares in use than there are", most=most, runs=len(runs))


def main():
    args = sys.argv[1:]
    if "--older" not in args:
        sys.exit(__doc__)
    older = pathlib.Path(args[args.index("--older") + 1]).resolve()
    if not (older / "pretend").exists():
        sys.exit(f"{older} has no `pretend`: cargo build --release --workspace in the older version")
    hours = float(args[args.index("--hours") + 1]) if "--hours" in args else 3
    notes = lab.Notes("day")
    folder = lab.Folder(notes)
    try:
        one = folder.add(Machine(folder, "day", SETTINGS))
        (one.path / "marks").mkdir()
        folder.watch("--cap-mb", "1024")
        one.register()
        day = Day(one, hours, older)
        try:
            day.live()
            day.at_last()
        except (lab.Gone, TimeoutError, RuntimeError, KeyError, OSError, sqlite3.Error, subprocess.SubprocessError) as error:
            notes.check(False, f"came to its end: {error!r}", machine=one.ask("machine")[1])
        day.say_how_it_goes("at the end")
        notes.say(f"  {dict(day.tally)}")
    finally:
        folder.clean_up()
    return lab.finish(notes, "day")


if __name__ == "__main__":
    sys.exit(main())
