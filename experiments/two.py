"""Two checks of `day` that have failed, looked at from the side of the jobs.

    two.py

  shares   400 jobs that each take all there is of something write down
           themselves when they begin and when they end. Do two of them ever
           overlap? The ledger may say so, because it writes down the end of a
           job a few milliseconds after its last process has gone.
  signals  150 jobs are cancelled while they start one short child after the
           other, and write down the number of each. Has every child that got a
           signal come from that very job?

Takes about two minutes.
"""

import json
import sqlite3
import sys
import time

import lab

NOW = "/usr/bin/perl -MTime::HiRes=time -e 'printf \"%.4f\\n\", time'"


def overlaps(runs):
    """By how much each run overlaps with the next one, if it does."""
    runs = sorted(runs)
    return [first[1] - second[0] for first, second in zip(runs, runs[1:]) if second[0] < first[1]]


def shares(one, marks, notes, count=400):
    for i in range(count):
        script = f"{NOW} > {marks}/{i}; /bin/sleep 0.0{i % 9 + 1}; {NOW} >> {marks}/{i}"
        one.submit("/bin/sh", "-c", script, mb=10, options=["--share", "license=100"])
    lab.wait_until(lambda: one.ask("list")[1]["totals"].get("succeeded", 0) >= count, 500, "all of them to end", every=1)
    own = overlaps(tuple(map(float, (marks / str(i)).read_text().split())) for i in range(count))
    db = sqlite3.connect(f"file:{one.home / 'ledger.db'}?mode=ro", uri=True)
    ledger = overlaps(db.execute("SELECT started_at, ended_at FROM attempts").fetchall())
    db.close()
    notes("results", jobs_with_all_shares=count, overlaps_by_their_own_clocks=len(own),
          overlaps_in_the_ledger=len(ledger), longest_in_the_ledger_ms=max(ledger, default=0))
    notes.check(not own, "no two jobs ran at once that each take all there is", seconds=own)
    notes.say(f"  overlaps: {len(own)} as the jobs say, {len(ledger)} in the ledger, {max(ledger, default=0)} ms at most")


def signals(one, marks, notes, count=150):
    script = "while :; do /bin/sleep 0.05 & echo $! >> \"$1\"; wait $!; done"
    files = [marks / f"children {i}" for i in range(count)]
    jobs = [one.submit("/bin/sh", "-c", script, "x", str(file), mb=5) for file in files]
    for i, job in enumerate(jobs):
        one.wait_for(job, "running", limit=120)
        time.sleep(0.12 + 0.003 * (i % 17))
        one.ask("cancel", job)
    for job in jobs:
        one.ask("wait", job, "--timeout", 30)
    children = {f"job {job}, run 1": set(map(int, file.read_text().split())) for job, file in zip(jobs, files)}
    one.gather()
    sent = [line for line in map(json.loads, one.signals) if line["sent"] and line["name"] == "sleep"]
    strange = [line for line in sent if line["pid"] not in children.get(line["why"], ())]
    notes("results", jobs_cancelled=count, children_that_got_a_signal=len(sent), not_from_that_job=len(strange))
    notes.check(sent and not strange, "every child that got a signal has come from that very job", strange=strange[:5])
    notes.say(f"  signals: {len(sent)} to short children, {len(strange)} of them not from the job that was cancelled")


def main():
    notes = lab.Notes("two")
    folder = lab.Folder(notes)
    try:
        one = folder.add(lab.SmallMachine(folder, "two", "[shares]\nlicense = 100\n"))
        marks = one.path / "marks"
        marks.mkdir()
        folder.watch("--cap-mb", "1024")
        one.register()
        shares(one, marks, notes)
        signals(one, marks, notes)
    except (lab.Gone, TimeoutError, RuntimeError, OSError) as error:
        notes.check(False, f"came to its end: {error!r}")
    finally:
        folder.clean_up()
    return lab.finish(notes, "two")


if __name__ == "__main__":
    sys.exit(main())
