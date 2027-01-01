#!/usr/bin/env python3
"""The queue with jobs that really use the GPU and its memory.

    try.py [--gb 3] [--seconds 30] [--wait 30] [--busy 40] [--also PID...]

  one     one job, on its own
  two     two at once
  cancel  two at once, and one is cancelled in the middle: how long until the
          machine has the memory back, and does the other one notice?

All the time it is written down how much memory the scheduler sees, how much
macOS counts for the job, and how much the GPU has given to it. If the first two
missed what the GPU has given, that is a failure. The jobs work out something
that can be checked, see gpu-task.swift, which is compiled first.

Nothing begins while others keep more than 40 % of the GPU busy (--busy) or need
the memory. That is looked at for ten seconds, again and again for 30 minutes at
most (--wait), before each of the three parts, and once more in the end.
Each job may take 6 GB and two minutes at most. All of it takes some minutes.

It cleans up after itself: when it is through, when something fails, and also if
you press Ctrl-C or close the window.
"""

import json
import os
import pathlib
import re
import shutil
import signal
import statistics
import subprocess
import sys
import threading
import time

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent.parent / "experiments"))

import lab
from readings import available_mb, sysctl

# What the program needs besides what it was asked to take.
BESIDES_GB = 0.4
# The guard ends everything if there is less. It must not come to that.
FLOOR_GB = 14


def gpu_percent():
    """How busy the GPU is, whoever uses it."""
    said = lab.output("/usr/sbin/ioreg", "-r", "-c", "IOAccelerator", "-d", "1")
    return max(map(int, re.findall(r'"Device Utilization %"=(\d+)', said)), default=-1)


def look(need_gb, most_percent):
    """Ten seconds of watching. Returns what is in the way, or None."""
    busy, room = [], []
    for _ in range(10):
        busy.append(gpu_percent())
        room.append(available_mb() / 1024)
        time.sleep(1)
    seen = {"gpu_percent": busy, "available_gb": round(min(room), 1),
            "pressure": sysctl("kern.memorystatus_vm_pressure_level")}
    if min(busy) < 0:
        return "macOS does not say how busy the GPU is", seen
    if statistics.median(busy) > most_percent:
        return f"others keep the GPU busy, {statistics.median(busy):.0f} %", seen
    if min(room) < need_gb or seen["pressure"] != 1:
        return f"there is less than {need_gb:.0f} GB to spare", seen
    return None, seen


def wait_for_quiet(notes, minutes, need_gb, most_percent):
    end, told = time.time() + minutes * 60, False
    while True:
        why, seen = look(need_gb, most_percent)
        notes("look", why=why, **seen)
        if why is None:
            return True
        if time.time() > end:
            notes.say(f"nothing more is started: {why}, for {minutes:g} minutes: {seen}")
            return False
        if not told:
            notes.say(f"waiting: {why}")
            told = True


def compiled():
    source, program = HERE / "gpu-task.swift", lab.BUILD / "gpu-task"
    if not program.exists() or program.stat().st_mtime < source.stat().st_mtime:
        subprocess.run(["/usr/bin/swiftc", "-O", source, "-o", program], check=True)
    return program


class Job:
    """One of them, and everything that was read about it."""

    def __init__(self, one, program, gb, seconds):
        self.one, self.gb = one, gb
        self.id = one.submit(program, "--gb", gb, "--seconds", seconds, mb=round((gb + BESIDES_GB) * 1024), gpu=True)
        self.seen, self.answer = [], None

    def lines(self):
        """What it has said itself."""
        try:
            text = self.one.job_file(self.id, "attempt-1.log").read_text()
        except FileNotFoundError:
            return []
        return [json.loads(line) for line in text.splitlines() if line.endswith("}")]

    def said(self, what):
        return [line for line in self.lines() if line["what"] == what]

    def compare(self):
        """For each second: what it says and what the scheduler saw closest to it, in
        MB. The first two seconds do not count: the scheduler looks once a second,
        and what it has then may be from before the memory was taken."""
        pairs, lines = [], self.said("working")
        for line in lines:
            if line["at"] - lines[0]["at"] < 2:
                continue
            at, seen = min(self.seen, key=lambda pair: abs(pair[0] - line["at"]), default=(0, 0))
            if abs(at - line["at"]) < 1.5:
                pairs.append((line["at"], line["footprint_mb"], line["gpu_mb"], round(seen * 1024)))
        return pairs


class Watch:
    """Looks at the jobs and the machine until it is told that this is enough."""

    def __init__(self, one, jobs):
        self.one, self.jobs, self.room, self.together = one, jobs, [], 0
        self.done = threading.Event()
        self.threads = [threading.Thread(target=work) for work in (self.machine, self.scheduler)]
        for thread in self.threads:
            thread.start()

    def machine(self):
        while not self.done.wait(0.1):
            self.room.append((time.time(), available_mb()))

    def scheduler(self):
        while not self.done.wait(0.25):
            code, answer = self.one.ask("list")
            running = {job["job"]: job for job in answer.get("running", [])}
            self.together = max(self.together, sum(job["phase"] == "running" for job in running.values()))
            for job in self.jobs:
                if (now := running.get(job.id)) and now.get("used_gb") is not None:
                    job.seen.append((time.time(), now["used_gb"]))

    def end(self):
        self.done.set()
        for thread in self.threads:
            thread.join()

    def level(self, begin, end):
        there = [mb for at, mb in self.room if begin <= at <= end]
        return statistics.median(there) if there else None


def ran_well(notes, name, job, early=False):
    """What it has worked out is right, and what was said about its memory fits."""
    result = (job.said("result") or [{}])[0]
    pairs = job.compare()
    notes("job", part=name, job=job.id, answer=job.answer, lines=job.lines(), pairs=pairs)
    state = "cancelled" if early else "succeeded"
    notes.check(job.answer["state"] == state, f"{name}: the job has {state}", answer=job.answer)
    notes.check(result.get("right") is True and result.get("stopped_early") is early, f"{name}: every number is right",
                result=result)
    left = (job.said("end") or [{}])[0].get("footprint_mb")
    notes.check(left is not None and left < 300, f"{name}: it has given the memory back before it ended", left=left)
    if notes.check(len(pairs) >= 3, f"{name}: its memory was read while it ran", pairs=len(pairs)):
        own, gpu, seen = (statistics.median(pair[n] for pair in pairs) for n in (1, 2, 3))
        off = max(abs(pair[3] - pair[1]) for pair in pairs)
        notes.check(abs(gpu - job.gb * 1024) < 100, f"{name}: it has really taken the memory", gpu_mb=gpu)
        notes.check(abs(seen - own) <= 0.05 * own, f"{name}: the scheduler sees what macOS counts", seen=seen, own=own)
        notes.say(f"  job {job.id}: the GPU gave it {gpu:.0f} MB, macOS counts {own:.0f} MB, the scheduler saw {seen:.0f} MB "
                  f"(at most {off:.0f} MB off); the GPU was busy {result.get('gpu_busy_share', 0) * 100:.0f} % of the time, "
                  f"{result.get('longest_piece_ms', 0):.1f} ms at once at most")
        # Both of them could have missed the same part of it.
        notes.check(abs(seen - gpu) <= 0.05 * gpu + 100, f"{name}: the scheduler sees all that the GPU has given",
                    seen=seen, gpu_mb=gpu)
        return {"gpu_mb": gpu, "macos_mb": own, "scheduler_mb": seen, "most_off_mb": off, "end_mb": left,
                "steps_per_s": round(result.get("steps", 0) / max(result.get("ran_s", 0), 1), 1),
                "gpu_busy_share": round(result.get("gpu_busy_share", 0), 3),
                "longest_piece_ms": round(result.get("longest_piece_ms", 0), 1)}
    return {}


def play(one, notes, results, name, program, gb, seconds, count, cancel=False):
    """One part. All jobs are handed in at once and watched to their end."""
    one.folder.still_allowed()
    notes.say(f"{name}: {count} of {gb:g} GB")
    before = statistics.median(available_mb() for _ in range(5))
    jobs = [Job(one, program, gb, seconds) for _ in range(count)]
    watch = Watch(one, jobs)
    try:
        for job in jobs:
            # The scheduler starts nothing while macOS is moving much memory to
            # the disk, so this may take a while without anything being wrong.
            lab.wait_until(lambda: one.folder.still_allowed() or job.said("working") or one.status(job.id).get("finished"),
                           180, f"job {job.id} to have its memory", every=0.1)
            if not job.said("working"):
                raise RuntimeError(f"job {job.id} has ended before it did any work")
        begun = time.time()
        # Each says something once a second, and the first two seconds do not count.
        lab.wait_until(lambda: time.time() - begun > 7 or one.folder.still_allowed(), 10, "some seconds of work", every=0.1)
        working = watch.level(begun + 1, begun + 3)
        if cancel:
            asked = time.time()
            one.ask("cancel", jobs[0].id)
            jobs[0].answer = one.wait_for(jobs[0].id, "cancelled", limit=60)
            gone = time.time()
            time.sleep(3)
            there, after = watch.level(asked - 1, asked), watch.level(gone + 1, gone + 3)
            line = there + 0.95 * (after - there)
            back = next((at - asked for at, mb in watch.room if at > asked and mb >= line), None)
            results["cancel"] = {"gone_after_s": round(gone - asked, 2), "memory_back_after_s": back and round(back, 2),
                                 "came_back_mb": round(after - there)}
            # What the machine has does not count as a check: in four seconds
            # others often take or give back a gigabyte. That the job itself has
            # let go of everything is looked at below.
            notes.say(f"  cancelled: gone after {gone - asked:.1f} s; the machine had {after - there:.0f} MB more, "
                      f"{'after ' + format(back, '.1f') + ' s' if back else 'at no clear time'}, of {gb * 1024:.0f}")
            notes.check(one.status(jobs[1].id)["state"] == "running", "cancel: the other one goes on")
        for job in jobs:
            if not job.answer:
                lab.wait_until(lambda: one.folder.still_allowed() or one.status(job.id).get("finished"),
                               seconds + 90, f"job {job.id} to end", every=0.5)
                job.answer = one.status(job.id)
    finally:
        watch.end()
    notes.check(watch.together == count, f"{name}: they really ran at the same time", most=watch.together)
    results[name] = {**results.get(name, {}), "machine_had_less_mb": round(before - working),
                     "jobs": [ran_well(notes, name, job, early=cancel and job is jobs[0]) for job in jobs]}
    notes.say(f"  the machine had {before - working:.0f} MB less while they worked")


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    others, args = list(map(int, args[also + 1:])), args[:also]
    options = {"--gb": "3", "--seconds": "30", "--wait": "30", "--busy": "40", "--task": None}
    if len(args) % 2 or not set(args[::2]) <= options.keys():
        sys.exit(__doc__)
    options.update(zip(args[::2], args[1::2]))
    gb, seconds, minutes, busy = (float(options[name]) for name in ("--gb", "--seconds", "--wait", "--busy"))
    if not (0 < gb <= 6 and 20 <= seconds <= 120):
        sys.exit("at most 6 GB, and 20 to 120 seconds")

    ways_to_stop = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)

    def interrupted(number, _):
        # Some shells send it twice. The second must not cut the cleaning up short.
        for each in ways_to_stop:
            signal.signal(each, signal.SIG_IGN)
        if number == signal.SIGHUP:
            # The window is gone, and writing to it would fail.
            sys.stdout = sys.stderr = open(os.devnull, "w")
        raise KeyboardInterrupt
    for number in ways_to_stop:
        signal.signal(number, interrupted)
    notes, results = lab.Notes("gpu"), {}
    # Only for trying out this script itself: another program that says the same.
    program = options["--task"] or compiled()

    def quiet(count):
        return wait_for_quiet(notes, minutes, FLOOR_GB + count * (gb + BESIDES_GB) + 4, busy)

    if not quiet(1):
        return 2
    folder, stopped = lab.Folder(notes, others=others), False
    try:
        # From there it is found if it should ever be left behind.
        program = shutil.copy2(program, folder.path / "bin" / "gpu-task")
        one = folder.lab("gpu")
        folder.watch("--cap-mb", str(round((2 * gb + 1.5) * 1024)))
        one.register()
        for name, count in (("one", 1), ("two", 2), ("cancel", 2)):
            if name != "one" and not quiet(count):
                raise lab.Gone("others needed the machine")
            play(one, notes, results, name, program, gb, seconds, count, cancel=name == "cancel")
            results["machine"] = one.ask("machine")[1]["gpu"]
        notes("results", **results)
    except KeyboardInterrupt:
        stopped = True
        notes.check(False, "somebody has interrupted it")
    except Exception as error:
        jobs = one.ask("list")[1]
        notes.check(False, f"came to its end: {error!r}", jobs=[jobs.get(part) for part in ("queued", "running", "finished")],
                    said=[file.read_text()[-2000:] for file in one.home.glob("jobs/*/attempt-*.log")])
    finally:
        folder.clean_up()
    if not stopped:
        why, seen = look(FLOOR_GB, busy)
        notes("look", why=why, **seen)
        notes.say(f"afterwards: {why or 'nothing is in the way'}, {seen['available_gb']} GB to spare")
    return lab.finish(notes, "gpu")


if __name__ == "__main__":
    sys.exit(main())
