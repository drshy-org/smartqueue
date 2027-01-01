#!/usr/bin/env python3
"""The same jobs as try.py, but with the queue that is installed on this Mac.

    installed.py [--limit 1800] [--quiet 20] [--parts one,two,third,cancel]

  one     one job, on its own
  two     two at once
  third   two at once and one more: does it wait, and does it say why?
  cancel  two at once, and one is cancelled in the middle

Nothing about the installed queue is changed, and nobody's jobs but our own are
touched: they are asked to end, never forced. No part begins before other
programs have left the GPU alone for some seconds (--quiet) and there are 20 GB
to spare. After --limit seconds it ends, whatever it is doing.
If somebody else needs the GPU in the middle of a part, our jobs are cancelled
and that part is done again later. If macOS runs short of memory or the GPU
reports an error, our jobs are cancelled, and that is the end of it. Each job
takes 3 GB for 30 seconds, and rests for most of it. So nothing here says how much
two jobs slow each other down that need all of the GPU.
"""

import collections
import importlib
import os
import pathlib
import plistlib
import re
import signal
import statistics
import subprocess
import sys
import threading
import time

part_of = importlib.import_module("try")
lab, available_mb, sysctl = part_of.lab, part_of.available_mb, part_of.sysctl

GB, SECONDS = 3, 30
ROOM_GB = 20
# What other programs may use of the GPU: before we begin, and while we run.
QUIET, CROWDED = 0.10, 0.25
# Less than this must not be left while we run.
FLOOR_GB = 12
# This one is a failure like any other, but it harms nobody: macOS takes the
# memory back when the program ends, which is right after that.
HARMLESS = "it has given the memory back before it ended"


class Crowded(Exception):
    """Somebody else needs the GPU."""


class Trouble(Exception):
    """Something that must not happen. Nothing more is started."""


def swap_mb():
    said = lab.output("/usr/sbin/sysctl", "-n", "vm.swapusage")
    return float(re.search(r"used = ([\d.]+)M", said)[1])


def gpu_times():
    """The time on the GPU so far, in seconds: {(entry, number): (program, time)}."""
    done = subprocess.run(["/usr/sbin/ioreg", "-a", "-l", "-r", "-c", "AGXDeviceUserClient"], capture_output=True)
    times = {}
    for entry in plistlib.loads(done.stdout) if done.stdout else []:
        who = entry.get("IOUserClientCreator", "").partition(", ")[2]
        for number, use in enumerate(entry.get("AppUsage", [])):
            times[entry["IORegistryEntryID"], number] = who, use.get("accumulatedGPUTime", 0) / 1e9
    return times


class Care:
    """Watches the machine from the beginning to the end, once a second."""

    def __init__(self, notes, limit, calm):
        self.notes, self.seen, self.done = notes, [], threading.Event()
        self.until, self.calm = time.time() + limit, calm
        self.ours, self.swap = False, swap_mb()
        self.thread = threading.Thread(target=self.watch)
        self.thread.start()

    def watch(self):
        at, before = time.monotonic(), gpu_times()
        while not self.done.wait(1):
            now, times = time.monotonic(), gpu_times()
            share = collections.Counter()
            for key, (who, used) in times.items():
                if key in before:
                    share[who] += max(0, used - before[key][1]) / (now - at)
            at, before = now, times
            screen, own = share.pop("WindowServer", 0), share.pop("gpu-task", 0)
            line = {"others": round(sum(share.values()), 3), "own": round(own, 3), "screen": round(screen, 3),
                    "available_gb": round(available_mb() / 1024, 2), "swap_mb": swap_mb(),
                    "pressure": sysctl("kern.memorystatus_vm_pressure_level")}
            self.seen.append(line)
            self.notes("machine", **line)

    def still_allowed(self):
        """Asked by everything that waits. Only while our jobs run is it a reason to stop."""
        if not self.thread.is_alive():
            raise Trouble("the machine is not watched any more")
        if time.time() > self.until:
            raise lab.Gone("the time is over")
        if not self.ours or not self.seen:
            return
        now = self.seen[-1]
        if now["pressure"] != 1 or now["available_gb"] < FLOOR_GB or now["swap_mb"] > self.swap + 200:
            raise Trouble(f"memory is short: {now}")
        if len(self.seen) >= 4 and statistics.mean(line["others"] for line in self.seen[-4:]) > CROWDED:
            raise Crowded(f"others use the GPU: {[line['others'] for line in self.seen[-4:]]}")

    def quiet(self):
        """Some seconds in which nobody needs the GPU or the memory."""
        told, begun = False, len(self.seen)
        while True:
            last = self.seen[max(begun, len(self.seen) - self.calm):]
            why = None
            if last and max(line["others"] for line in last) > QUIET:
                why = "others use the GPU"
            elif last and (min(line["available_gb"] for line in last) < ROOM_GB or last[-1]["pressure"] != 1):
                why = f"less than {ROOM_GB} GB to spare"
            elif len(last) == self.calm:
                return
            if why and not told:
                told = True
                self.notes.say(f"waiting: {why}")
            self.still_allowed()
            time.sleep(1)

    def end(self):
        self.done.set()
        self.thread.join()


class Installed(lab.Lab):
    """The queue that somebody uses. It is only talked to."""

    def __init__(self, notes, care):
        self.notes, self.folder, self.path = notes, care, lab.READINGS
        self.program = str(pathlib.Path.home() / ".local/bin/smartqueue")
        self.home = pathlib.Path.home() / ".smartqueue"
        self.env = {name: value for name, value in os.environ.items() if not name.startswith("SMARTQUEUE_")}
        self.jobs = []

    def register(self, limit=30):
        raise NotImplementedError("it is not ours to start")

    unregister = end_jobs = register

    def submit(self, *command, **facts):
        job = super().submit(*command, options=["--by", "gpu trial"], **facts)
        self.jobs.append(job)
        return job

    def strangers(self):
        """Jobs that are waiting or running and are not from us."""
        answer = self.ask("list")[1]
        return [job["job"] for part in ("queued", "running") for job in answer[part] if job["job"] not in self.jobs]

    def let_go(self):
        """Ask whatever is left of ours to end, and wait for it."""
        answer = self.ask("list")[1]
        left = [job["job"] for part in ("queued", "running") for job in answer.get(part, []) if job["job"] in self.jobs]
        for job in left:
            self.ask("cancel", job)
        for job in left:
            self.ask("wait", job, "--timeout", 60)
        if left:
            self.notes("cancelled_at_last", jobs=left)
        return [job for job in left if not self.status(job).get("finished")]


def third(one, notes, results, program):
    """Two run, and one more is handed in."""
    care = one.folder
    notes.say(f"third: 2 of {GB} GB, and then one more")
    jobs = [part_of.Job(one, program, GB, SECONDS) for _ in range(2)]
    watch = part_of.Watch(one, list(jobs))
    try:
        for job in jobs:
            lab.wait_until(lambda: care.still_allowed() or job.said("working") or one.status(job.id).get("finished"),
                           120, f"job {job.id} to have its memory", every=0.1)
        last = part_of.Job(one, program, GB, 20)
        watch.jobs.append(last)
        reasons = collections.Counter()
        text = subprocess.run([one.program, "status", str(last.id)], env=one.env, cwd=one.path,
                              capture_output=True, text=True).stdout.strip()
        while not any(one.status(job.id).get("finished") for job in jobs):
            care.still_allowed()
            now = one.status(last.id)
            # One of them may have ended between the two questions.
            if any(job.said("end") for job in jobs):
                break
            reasons[f"{now['state']}: {now.get('reason')}"] += 1
            time.sleep(0.25)
        for job in [*jobs, last]:
            lab.wait_until(lambda: care.still_allowed() or one.status(job.id).get("finished"), SECONDS + 90,
                           f"job {job.id} to end", every=0.25)
            job.answer = one.status(job.id)
    finally:
        watch.end()
    ended, begun = min(job.said("end")[0]["at"] for job in jobs), last.said("begin")[0]["at"]
    notes("third", reasons=reasons, text=text)
    notes.check(len(reasons) > 0 and all(reason.startswith("queued") for reason in reasons),
                "third: it waits as long as two are running", reasons=reasons)
    notes.check(all("GPU" in reason for reason in reasons), "third: it says that it waits for the GPU", reasons=reasons)
    notes.check(watch.together == 2, "third: never more than two at once", most=watch.together)
    notes.check(begun > ended, "third: it begins after one has ended", begun=begun, ended=ended)
    notes.say(f"  the third waited with: {'; '.join(reasons)}; it began {begun - ended:.1f} s after the first had ended")
    results["third"] = {"said": list(reasons), "began_after_s": round(begun - ended, 2),
                        "jobs": [part_of.ran_well(notes, "third", job) for job in [*jobs, last]]}


def cancel(one, notes, results, program):
    """Two run, and one of them is cancelled. The other one goes on for long
    enough to see what the machine has half a minute later."""
    care = one.folder
    notes.say(f"cancel: 2 of {GB} GB, and one is cancelled")
    jobs = [part_of.Job(one, program, GB, 50) for _ in range(2)]
    watch, readings = part_of.Watch(one, jobs), {}

    def read(name):
        readings[name] = {"available_mb": round(statistics.median(available_mb() for _ in range(5))),
                          "swap_mb": swap_mb(), "pressure": sysctl("kern.memorystatus_vm_pressure_level")}

    def pause(seconds):
        end = time.time() + seconds
        lab.wait_until(lambda: care.still_allowed() or time.time() > end, seconds + 5, "some seconds to pass", every=0.1)
    try:
        for job in jobs:
            lab.wait_until(lambda: care.still_allowed() or job.said("working") or one.status(job.id).get("finished"),
                           120, f"job {job.id} to have its memory", every=0.1)
        pause(7)
        read("before")
        asked = time.time()
        one.ask("cancel", jobs[0].id)
        jobs[0].answer = one.wait_for(jobs[0].id, "cancelled", limit=60)
        gone = time.time()
        read("just after")
        pause(10)
        read("10 s later")
        pause(20)
        read("30 s later")
        notes.check(one.status(jobs[1].id)["state"] == "running", "cancel: the other one goes on")
        lab.wait_until(lambda: care.still_allowed() or one.status(jobs[1].id).get("finished"), 120,
                       f"job {jobs[1].id} to end", every=0.25)
        jobs[1].answer = one.status(jobs[1].id)
    finally:
        watch.end()
    before = readings["before"]["available_mb"]
    line = before + 0.95 * GB * 1024
    back = next((round(at - asked, 2) for at, mb in watch.room if at > asked and mb >= line), None)
    notes.say(f"  cancelled: gone after {gone - asked:.1f} s; the machine had "
              + ", ".join(f"{now['available_mb'] - before:+d} MB {name}" for name, now in readings.items() if name != "before")
              + f"; 95 % of {GB} GB were back {'after ' + str(back) + ' s' if back else 'at no clear time'}")
    results["cancel"] = {"gone_after_s": round(gone - asked, 2), "memory_back_after_s": back, "readings": readings,
                         "jobs": [part_of.ran_well(notes, "cancel", job, early=job is jobs[0]) for job in jobs]}


def main():
    args, options = sys.argv[1:], {"--limit": "1800", "--quiet": "20", "--parts": "one,two,third,cancel"}
    if len(args) % 2 or not set(args[::2]) <= options.keys():
        sys.exit(__doc__)
    options.update(zip(args[::2], args[1::2]))
    chosen = options["--parts"].split(",")
    if not set(chosen) <= {"one", "two", "third", "cancel"}:
        sys.exit(__doc__)
    ways_to_stop = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)

    def interrupted(number, _):
        for each in ways_to_stop:
            signal.signal(each, signal.SIG_IGN)
        raise KeyboardInterrupt
    for number in ways_to_stop:
        signal.signal(number, interrupted)

    notes, results = lab.Notes("gpu-installed"), {}
    program, care = part_of.compiled(), Care(notes, float(options["--limit"]), int(options["--quiet"]))
    one, code = Installed(notes, care), 1
    ledger_of_signals = one.home / "logs/signals.jsonl"
    signals_before = ledger_of_signals.read_text().splitlines() if ledger_of_signals.exists() else []
    parts = {
        "one": lambda: part_of.play(one, notes, results, "one", program, GB, SECONDS, 1),
        "two": lambda: part_of.play(one, notes, results, "two", program, GB, SECONDS, 2),
        "third": lambda: third(one, notes, results, program),
        "cancel": lambda: cancel(one, notes, results, program),
    }
    try:
        for name, play in parts.items():
            if name not in chosen:
                continue
            while name not in results or "jobs" not in results[name]:
                care.quiet()
                if left := one.strangers():
                    raise lab.Gone(f"somebody else has jobs in the queue: {left}")
                care.ours, begun = True, len(care.seen)
                try:
                    play()
                except Crowded as why:
                    notes.say(f"  {name} is given up and done again later: {why}")
                    results.pop(name, None)
                    if one.let_go():
                        raise Trouble("a job of ours does not end") from None
                finally:
                    care.ours = False
                    results.setdefault("machine", {})[name] = care.seen[begun:]
            if any(HARMLESS not in failure for failure in notes.failures):
                raise Trouble("no further part after a failure")
        # What the machine has when nothing of ours is left is written down as well.
        time.sleep(4)
    except lab.Gone as why:
        notes.say(f"nothing more is started: {why}")
        code = 2
    except KeyboardInterrupt:
        notes.check(False, "somebody has interrupted it")
    except Exception as error:
        notes.check(False, f"came to its end: {error!r}")
    finally:
        notes.check(not one.let_go(), "all of our jobs have ended")
        care.end()
    # The queue writes down each signal. Ours were asked to end, and nobody else.
    after = ledger_of_signals.read_text().splitlines() if ledger_of_signals.exists() else []
    sent = [line for line in after if line not in set(signals_before)]
    notes("signals", lines=sent)
    notes.check(not any("SIGKILL" in line or '"signal":9' in line for line in sent), "nobody was forced to end", sent=sent)
    machine = [line for lines in results.get("machine", {}).values() for line in lines]
    if machine:
        notes.say(f"the machine while they ran: at least {min(line['available_gb'] for line in machine)} GB to spare, "
                  f"swap {care.swap:.0f} MB before and {max(line['swap_mb'] for line in machine):.0f} MB at most, "
                  f"pressure level {max(line['pressure'] for line in machine)} at most")
    notes("results", **results)
    return lab.finish(notes, "gpu-installed") or (code if code == 2 else 0)


if __name__ == "__main__":
    sys.exit(main())
