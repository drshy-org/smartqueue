"""Does the scheduler stay small and quick with a lot to look after?

    many.py [--minutes N] [--also PID...]

The machine is a pretended one, see `lab.SmallMachine`. 30,000 jobs have ended
some time ago, 20 run with 10 processes each and only sleep, 900 wait, and 100
clients wait for results. Then 50 more are handed in within a second. After
that nothing happens for N minutes (10 if nothing is said), and at last some
jobs are stopped.

Limits: every job that is handed in has its number within 2 seconds; the
scheduler takes less than 100 MB and less than 5 % of a core; while nothing
happens only the most that a job has ever used is written to the ledger, once a
minute at most for each job; and a stop is written down within a second.
"""

import json
import socket
import sqlite3
import statistics
import sys
import threading
import time

import lab

OLD, RUNNING, PROCESSES, WAITING, CLIENTS, MORE = 30_000, 20, 10, 900, 100, 50
DAY_MS = 86_400_000
# In MB. Half of the machine is taken by those that run, so this does not fit.
TOO_MUCH = 1500
# The smallest programs there are. All end by themselves within two hours.
SLEEPERS = f"i=1; while [ $i -lt {PROCESSES} ]; do /bin/sleep 7200 & i=$((i+1)); done; wait"


class Client:
    """Talks to the scheduler as the program does, but without a process."""

    def __init__(self, one, **request):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(str(one.home / "smartqueue.sock"))
        self.socket.sendall(json.dumps({"protocol": 1, "version": "many", "request": request}).encode() + b"\n")
        self.lines = self.socket.makefile("rb")
        if "received" not in json.loads(self.lines.readline()):
            raise RuntimeError("the scheduler has not taken the request")

    def answer(self):
        with self.socket, self.lines:
            answer = json.loads(self.lines.readline())
        if "error" in answer:
            raise RuntimeError(f"not accepted: {answer}")
        return answer


def ask(one, **request):
    return Client(one, **request).answer()


def ledger(one):
    """Only to read."""
    return sqlite3.connect(f"file:{one.home / 'ledger.db'}?mode=ro", uri=True, isolation_level=None,
                           check_same_thread=False)


def in_threads(count, work):
    """Do this for every number below `count`, a few at a time."""
    todo, failed = iter(range(count)), []
    taking = threading.Lock()

    def go_on():
        while not failed:
            with taking:
                n = next(todo, None)
            if n is None:
                return
            try:
                work(n)
            except (OSError, RuntimeError, ValueError) as error:
                failed.append(error)

    threads = [threading.Thread(target=go_on) for _ in range(4)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    if failed:
        raise failed[0]


def grow_old(one):
    """The ledger of somebody who has used this for a month. One job has really
    run; all others are copies of what the scheduler has written about it."""
    job = one.submit("/usr/bin/true", mb=10)
    one.wait_for(job, "succeeded")
    one.unregister()
    db = sqlite3.connect(one.home / "ledger.db", isolation_level=None)
    db.execute("BEGIN IMMEDIATE")
    # They have ended in the last 29 days, one after the other.
    db.execute("CREATE TEMP TABLE copies AS WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?) "
               "SELECT i, ? + i AS id, (? - i) * ? AS ago FROM n", (OLD - 1, job, OLD, 29 * DAY_MS // OLD))
    changed = {"job_id": "c.id", "request_id": "t.request_id || '-' || c.i", "line_no": "t.line_no + c.i",
               "event_id": "NULL"}
    times = {"submitted_at", "queued_at", "updated_at", "created_at", "started_at", "ended_at", "at"}
    for table in ("jobs", "attempts", "events"):
        columns = [row[1] for row in db.execute(f"PRAGMA table_info({table})")]
        values = [f"t.{c} - c.ago" if c in times else changed.get(c, f"t.{c}") for c in columns]
        db.execute(f"INSERT INTO {table} ({', '.join(columns)}) SELECT {', '.join(values)} FROM {table} t, copies c "
                   f"WHERE t.job_id = ?", (job,))
    db.execute("COMMIT")
    count = db.execute("SELECT count(*) FROM jobs WHERE state = 'succeeded'").fetchone()[0]
    db.close()
    # Whoever tidies up walks through all of these.
    jobs, log = one.home / "jobs", one.job_file(job, "attempt-1.log")
    for n in range(1, OLD):
        folder = jobs / str(job + n)
        folder.mkdir(mode=0o700)
        (folder / log.name).write_bytes(b"done\n")
    return count


class Watch:
    """Reads the ledger all the time, and finds out what has been written."""

    def __init__(self, one):
        self.one, self.over = one, threading.Event()
        self.files = [one.home / name for name in ("ledger.db", "ledger.db-wal")]
        # When, how often since the last look, and what has changed by that.
        self.written, self.touched = [], []
        self.thread = threading.Thread(target=self.follow)

    def look(self, db, before):
        """How often it has been written, and if that is news, everything in it
        that may have changed. All at one moment."""
        db.execute("BEGIN")
        writes = db.execute("SELECT writes FROM meta").fetchone()["writes"]
        if before and before[0] == writes:
            db.execute("COMMIT")
            return before
        there = {("events", "", 0): db.execute("SELECT count(*) FROM events").fetchone()[0]}
        for table, key, which in (("meta", "only_row", "1"), ("jobs", "job_id", "state IN ('queued', 'running')"),
                                  ("attempts", "job_id", "phase = 'running'"), ("stops", "job_id", "1")):
            for row in db.execute(f"SELECT * FROM {table} WHERE {which}"):
                there |= {(table, column, row[key]): row[column] for column in row.keys() if column != "writes"}
        db.execute("COMMIT")
        return writes, there

    def follow(self):
        db = ledger(self.one)
        db.row_factory = sqlite3.Row
        before, files = self.look(db, None), None
        while not self.over.wait(0.25):
            now = self.look(db, before)
            if now is not before:
                changed = [name for name in now[1].keys() | before[1].keys() if now[1].get(name) != before[1].get(name)]
                self.written.append((time.time(), now[0] - before[0], sorted(changed)))
                before = now
            stats = [(s.st_size, s.st_mtime_ns) for path in self.files if path.exists() for s in [path.stat()]]
            if files and stats != files:
                self.touched.append(time.time())
            files = stats
        db.close()

    def __enter__(self):
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.over.set()
        self.thread.join()


def hand_in(one, check):
    """50 clients within a second, each a program of its own as in life."""
    took, wrong = [], []

    def submit(n):
        time.sleep(n / MORE)
        begun = time.monotonic()
        code, answer = one.try_submit("/usr/bin/true", mb=TOO_MUCH)
        took.append(time.monotonic() - begun)
        if code != 0 or not answer.get("job"):
            wrong.append(answer)

    threads = [threading.Thread(target=submit, args=(n,)) for n in range(MORE)]
    begun = time.monotonic()
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    took = lab.Series(took)
    check(not wrong and len(took) == MORE, "all of them have a number", wrong=wrong[:3])
    check(max(took) < 2, "each within 2 seconds", seconds=took)
    one.notes("results", **{f"seconds until one of {MORE} has its number": took})
    one.notes.say(f"{MORE} submissions in {time.monotonic() - begun:.1f} s: {took}")


def nothing_happens(one, check, who, minutes):
    """The scheduler has a lot to look after, but nothing to do."""
    with Watch(one) as watch:
        begun, begun_at, before = time.monotonic(), time.time(), lab.usage(who["pid"])
        readings = [before[1]]
        while time.monotonic() - begun < minutes * 60:
            time.sleep(min(5, max(0.1, minutes * 60 - (time.monotonic() - begun))))
            one.folder.still_allowed()
            readings.append(lab.usage(who["pid"])[1])
        after, took = lab.usage(who["pid"]), time.monotonic() - begun
    share = 100 * (after[0] - before[0]) / took
    peaks, others = {}, []
    for at, count, changed in watch.written:
        about = [job for table, column, job in changed if (table, column) == ("attempts", "peak_mb")]
        for job in about:
            peaks.setdefault(job, []).append(at)
        # To save a peak is one write, and changes nothing else but the times.
        rest = [name for name in changed if name[1] not in ("peak_mb", "updated_at", "last_alive_at")]
        if rest or count > len(about):
            others.append((at - begun_at, count, len(about), rest))
    pauses = [b - a for times in peaks.values() for a, b in zip(times, times[1:])]
    writes = sum(count for _, count, _ in watch.written)
    one.notes("idle", seconds=took, cpu_seconds=after[0] - before[0], memory=readings, written=watch.written,
              touched=watch.touched)
    ever = lab.most_memory(who["pid"])
    check(max(readings) <= ever < 100, "it has stayed below 100 MB all the time", most=ever, now=readings[-1])
    check(share < 5, "it takes less than 5 % of a core", percent=share)
    check(not others, "nothing but peaks is written", others=others)
    # We look every 0.25 s.
    check(all(p > 59 for p in pauses), "that of each job once a minute at most", pauses=pauses)
    check(len(watch.touched) <= len(watch.written) + 1, "the files change only then", changes=len(watch.touched))
    one.notes("results", **{f"with {RUNNING} running, {WAITING + MORE} waiting and {CLIENTS} clients": {
        "minutes": round(took / 60, 1), "percent of a core": round(share, 2), "MB": round(statistics.median(readings), 1),
        "MB at most, ever": round(ever, 1), "times the ledger was written": writes}})
    one.notes.say(f"nothing happens for {took / 60:.1f} minutes: {share:.2f} % of a core, "
                  f"{statistics.median(readings):.1f} MB, at most {ever:.1f} since it began; the ledger was written "
                  f"{writes} times, at {len(watch.written)} moments, and its files changed {len(watch.touched)} times")


def written_down(one, db, job, limit=10):
    """When the ledger says that this job was asked to stop."""
    lab.wait_until(lambda: db.execute("SELECT 1 FROM stops WHERE job_id = ?", (job,)).fetchone(), limit,
                   "the stop to be written down", every=0.005)
    return time.time()


def told(one, job):
    """When its supervisor was sent the signal."""
    log = one.home / "logs/signals.jsonl"
    lines = map(json.loads, log.read_text().splitlines()) if log.exists() else []
    return next((line["at"] / 1000 for line in lines if line["sent"] and f"job {job}," in line["why"]), None)


def stops(one, check, jobs, clients):
    db = ledger(one)
    took, heard = [], []
    for job in jobs[:5]:
        begun = time.time()
        one.ask("cancel", job)
        took.append(written_down(one, db, job) - begun)
        state = clients[job].answer()["job"]["state"]
        heard.append(time.time() - begun)
        check(state == "cancelled", "whoever waits for it hears that", state=state)
    # The same if it is the scheduler that wants it.
    one.claim(pressure=4)
    lab.wait_until(lambda: db.execute("SELECT count(*) FROM stops").fetchone()[0] > 5, 10, "one to be stopped for memory",
                   every=0.005)
    seen = time.time()
    one.claim(pressure=1)
    job = db.execute("SELECT job_id FROM stops ORDER BY asked_at DESC").fetchone()[0]
    sent = lab.wait_until(lambda: told(one, job), 5, "the signal")
    db.close()
    took, heard = lab.Series(took), lab.Series(heard)
    check(max(took) < 1, "a stop is written down within a second", seconds=took)
    check(seen - sent < 1, "also one to save memory", seconds=seen - sent)
    one.notes("results", **{"seconds until a stop is in the ledger": took})
    one.notes.say(f"from the request to the ledger: {took}; until the client hears that it is over: {heard}; "
                  f"to save memory, after the signal: {seen - sent:.2f} s")


def many(one, check, minutes):
    begun = time.time()
    check(grow_old(one) == OLD, f"{OLD} old jobs are in the ledger")
    size = (one.home / "ledger.db").stat().st_size
    one.notes.say(f"{OLD} old jobs written in {time.time() - begun:.0f} s, the ledger has {size / 2**20:.0f} MB")
    begun = time.time()
    who = one.register(limit=60)
    one.notes.say(f"the scheduler answers after {time.time() - begun:.1f} s")
    check(one.ask("list")[1]["totals"] == {"succeeded": OLD}, "it knows all of them")
    one.folder.still_allowed()

    jobs = [one.submit("/bin/sh", "-c", SLEEPERS, mb=100) for _ in range(RUNNING)]
    for job in jobs:
        one.wait_for(job, "running")
    begun = time.time()
    waiting = [None] * WAITING

    def wait_in_line(n):
        waiting[n] = ask(one, op="submit", command=["/usr/bin/true"], cwd=str(one.path), need_mb=TOO_MUCH, stop_mb=None,
                         remind_secs=None, level="normal", can_stop=True, uses_gpu=False, request_id=f"line-{n}",
                         submitted_by=f"client {n % 7}", env={"PATH": "/usr/bin:/bin"})["job"]["job"]

    in_threads(WAITING, wait_in_line)
    one.notes.say(f"{WAITING} more submitted in {time.time() - begun:.0f} s")
    # Two for each that runs, the others for some that do not.
    clients = {job: Client(one, op="wait", job=job, timeout_ms=None) for job in jobs}
    others = (jobs + waiting)[:CLIENTS - RUNNING]
    kept = [Client(one, op="wait", job=job, timeout_ms=None) for job in others]
    hand_in(one, check)

    listed = one.ask("list")[1]["totals"]
    check(listed == {"succeeded": OLD, "running": RUNNING, "queued": WAITING + MORE}, "all are there", totals=listed)
    clients_waiting = one.ask("machine")[1]["clients_waiting"]
    check(clients_waiting == CLIENTS, "all clients wait", clients=clients_waiting)
    family = [pid for job in jobs for pid in lab.family(one.supervisor(job, 1)["unique"])]
    one.family = {pid: lab.ident(pid) for pid in family}
    sizes = [u[1] for pid in [*family, *(one.supervisor(job, 1)["pid"] for job in jobs)] if (u := lab.usage(pid))]
    check(len(family) >= RUNNING * PROCESSES, "every job has its processes", processes=len(family))
    one.notes.say(f"{len(family)} processes and {RUNNING} supervisors take {sum(sizes):.0f} MB")
    time.sleep(10)

    nothing_happens(one, check, who, minutes)
    check(one.daemon() == who, "it is still the same scheduler")
    stops(one, check, jobs, clients)
    del kept


def tidy(one, check):
    """Nothing starts any more, and whatever runs is stopped."""
    one.claim(outside_mb=4096)
    left = [job["job"] for job in one.ask("list", "--state", "running")[1].get("running", [])]
    for job in left:
        one.ask("cancel", job)
    for job in left:
        one.wait_for(job, "cancelled", limit=60)
    alive = [pid for pid, who in getattr(one, "family", {}).items() if who and lab.ident(pid) == who]
    check(not alive, "none of their processes is left", alive=alive)


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    minutes = float(args[1]) if args[:also] and args[0] == "--minutes" else 10
    notes = lab.Notes("many")
    folder = lab.Folder(notes, others=map(int, args[also + 1:]))
    try:
        one = folder.add(lab.SmallMachine(folder, "many"))
        folder.watch()
        one.register()
        try:
            many(one, notes.check, minutes)
        except (TimeoutError, RuntimeError, KeyError, OSError, sqlite3.Error) as error:
            notes.check(False, f"came to its end: {error!r}", machine=one.ask("machine")[1])
        finally:
            if one.registered():
                tidy(one, notes.check)
    finally:
        folder.clean_up()
    return lab.finish(notes, "many")


if __name__ == "__main__":
    sys.exit(main())
