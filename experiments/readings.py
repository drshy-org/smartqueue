"""How well do the numbers fit that everything is decided by?

    readings.py [--also PID...]

  amounts   a job takes 1 GB, nine times each of random data and of a file that
            is only mapped. Compared are the real size, what the scheduler says
            that the job uses, and how much more the whole machine has when it
            ends
  returns   a job of 2 GB is stopped, nine times by asking and nine times by
            force: how long until the machine has the memory back?

Other programs take and give memory at the same time, often more than the job
within ten seconds. So only the moment around its end is compared, and of nine
turns only the middle one counts.
"""

import ctypes
import statistics
import subprocess
import sys
import threading
import time

import lab

MB = 1 << 20
TURNS = 9
libc = ctypes.CDLL(None)
MAPPED = """
import mmap, sys, time
with open(sys.argv[1], 'rb') as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as all:
    total = sum(all[at] for at in range(0, len(all), 4096))
    time.sleep(60)
"""


def sysctl(name):
    value, size = ctypes.c_uint64(0), ctypes.c_size_t(8)
    libc.sysctlbyname(name.encode(), ctypes.byref(value), ctypes.byref(size), None, 0)
    return value.value


def available_mb():
    """What macOS could give away at once: free, or only a copy of a file."""
    pages = sum(map(sysctl, ("vm.page_free_count", "vm.page_purgeable_count", "vm.page_pageable_external_count")))
    return pages * sysctl("vm.pagesize") / MB


def came_back(readings):
    """How much there was before and after, and when 95 % of the difference was
    there, in seconds after the end of the job. Only what is close to its end
    counts: within seconds other programs take or give more than the job had."""
    level = lambda begin, end: statistics.median(mb for at, mb in readings if begin <= at <= end)
    before, after = level(-0.8, -0.2), level(1, 2.5)
    line = before + 0.95 * (after - before)
    return before, after, next(at for at, mb in readings if at > -0.8 and mb >= line)


def around_the_end(one, job):
    """Cancel it. How much there was before and after, when it was back, and all readings."""
    supervisor = one.supervisor(job, 1)
    pids = {pid: lab.ident(pid)[0] for pid in lab.family(supervisor["unique"])}
    readings, done = [], threading.Event()

    def read():
        while not done.is_set():
            there = any((i := lab.ident(pid)) and i[0] == unique for pid, unique in pids.items())
            readings.append((time.time(), available_mb(), there))
            time.sleep(0.1)

    reader = threading.Thread(target=read)
    reader.start()
    try:
        time.sleep(1)
        one.ask("cancel", job)
        one.wait_for(job, "cancelled")
        time.sleep(4)
    finally:
        done.set()
        reader.join()
    gone = next(at for at, _, there in readings if not there)
    readings = [(at - gone, mb) for at, mb, _ in readings]
    return *came_back(readings), readings


def amounts(one, notes, results):
    file = one.folder.path / "mapped"
    subprocess.run(["/bin/dd", "if=/dev/urandom", f"of={file}", "bs=1m", "count=1024"], check=True, capture_output=True)
    commands = {"random data": [one.fake_task, "--mb", 1024, "--cap-mb", 1100, "--seconds", 60],
                "a mapped file": ["/usr/bin/python3", "-c", MAPPED, file]}
    for name, command in commands.items():
        said, missing = [], []
        for turn in range(TURNS):
            one.folder.still_allowed()
            job = one.submit(*command, mb=1200)
            one.wait_for(job, "running")
            # Reading or making a GB takes a moment.
            time.sleep(5)
            used = one.status(job)["used_gb"] * 1024
            before, after, _, _ = around_the_end(one, job)
            said.append(used)
            missing.append(after - before)
            notes("amount", kind=name, turn=turn, before=before, used=used, less=after - before)
        results[name] = {"real size in MB": 1024, "said to use": lab.Series(said, "MB"),
                         "the machine has less": lab.Series(missing, "MB")}
        notes.say(f"{name}, 1024 MB: said to use {statistics.median(said):.0f} MB, "
                  f"the machine had {statistics.median(missing):.0f} MB less")
        if name == "random data":
            both = [statistics.median(said), statistics.median(missing)]
            notes.check(all(abs(value - 1024) <= 102 for value in both), "all three are within 10 %", values=both)
    file.unlink()


def returns(one, notes, results):
    for how in ("asked", "killed"):
        more = ["--ignore-term"] if how == "killed" else []
        seconds, alls = [], []
        for turn in range(TURNS):
            one.folder.still_allowed()
            job = one.submit(one.fake_task, "--mb", 2048, "--cap-mb", 2100, "--seconds", 120, *more, mb=2200)
            one.wait_for(job, "running")
            time.sleep(5)
            before, after, back, readings = around_the_end(one, job)
            notes("returned", how=how, turn=turn, before=before, after=after, back=back, readings=readings)
            seconds.append(back)
            alls.append(after - before)
        notes.check(abs(statistics.median(alls) - 2048) <= 205, f"{how}: the memory comes back", mb=alls)
        results[f"back after a job was {how}"] = {"seconds after its end": lab.Series(seconds),
                                                 "MB of 2048": lab.Series(alls, "MB")}
        notes.say(f"{how}: 95 % is back {statistics.median(seconds):.1f} s after the end of the job, "
                  f"{max(seconds):.1f} s at most; {statistics.median(alls):.0f} of 2048 MB")
        notes.check(max(seconds) < 10, "sooner than the next job would be stopped", longest=max(seconds))


def main():
    args = sys.argv[1:]
    notes = lab.Notes("readings")
    folder = lab.Folder(notes, others=map(int, args[1:] if args[:1] == ["--also"] else args))
    results = {}
    try:
        one = folder.lab("one")
        folder.watch()
        one.register()
        for part in (amounts, returns):
            try:
                part(one, notes, results)
            except (TimeoutError, RuntimeError, KeyError) as error:
                notes.check(False, f"{part.__name__}: came to its end", error=repr(error))
                for job in one.ask("list")[1]["running"]:
                    one.ask("cancel", job["job"], "--force")
                    one.ask("wait", job["job"], "--timeout", 30)
    finally:
        folder.clean_up()
    notes("results", **results)
    return lab.finish(notes, "readings")


if __name__ == "__main__":
    sys.exit(main())
