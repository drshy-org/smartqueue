"""Does launchd start the scheduler, does a supervisor report the right exit
code, what does an idle scheduler cost, and how long does a full sync take?"""

import fcntl
import json
import os
import statistics
import sys
import time

import lab

IDLE_SECONDS = float(os.environ.get("IDLE_SECONDS", 600))


def stops(one, notes, results):
    """From the request to stop until every process is gone and that is on
    record. The stubborn ones ignore it and are ended after a grace period."""
    polite = []
    for i in range(20):
        job = one.submit(one.fake_task, "--seconds", "60", "--children", "3")
        one.wait_for(job, "running")
        time.sleep(0.3)
        begun = time.perf_counter()
        one.ask("cancel", job)
        one.ask("wait", job)
        polite.append(time.perf_counter() - begun)
    results["stop_s"] = lab.Series(polite)
    stubborn = []
    for i in range(3):
        job = one.submit(one.fake_task, "--seconds", "60", "--ignore-term")
        one.wait_for(job, "running")
        time.sleep(0.3)
        begun = time.perf_counter()
        one.ask("cancel", job)
        one.ask("wait", job)
        stubborn.append(time.perf_counter() - begun)
    results["stop_stubborn_s"] = lab.Series(stubborn)
    notes.say(f"from cancel to all gone, 4 processes: {results['stop_s']}; "
              f"if they ignore it: {results['stop_stubborn_s']}")


def full_syncs(path, notes, results):
    times = []
    fd = os.open(path, os.O_CREAT | os.O_WRONLY | os.O_APPEND, 0o600)
    for i in range(100):
        os.write(fd, f"line {i}\n".encode())
        begun = time.perf_counter()
        fcntl.fcntl(fd, lab.F_FULLFSYNC)
        times.append((time.perf_counter() - begun) * 1000)
        time.sleep(0.1)
    os.close(fd)
    notes("full_syncs", ms=[round(t, 3) for t in times])
    results["full_sync_ms"] = lab.Series(times, "ms")
    times.sort()
    notes.say(f"100 full syncs: median {statistics.median(times):.2f} ms, "
              f"95th {times[94]:.2f} ms, longest {times[-1]:.2f} ms")


def main():
    notes = lab.Notes("exp1")
    folder = lab.Folder(notes, others=map(int, [a for a in sys.argv[1:] if a != "--also"]))
    results = {}
    try:
        one = folder.lab("one")
        folder.watch()
        begun = time.time()
        daemon = one.register()
        notes.say(f"launchd started the scheduler; it answered after {time.time() - begun:.2f} s")

        for command, code, state, output in [
            (["/bin/echo", "hello there"], 0, "succeeded", "hello there\n"),
            (["/bin/sh", "-c", "echo oops; exit 7"], 7, "failed", "oops\n"),
            (["/usr/bin/python3", "-c", "import signal; signal.raise_signal(15)"], 128 + 15, "failed", ""),
        ]:
            begun = time.time()
            job = one.submit(*command)
            accepted = time.time() - begun
            got, answer = one.ask("wait", job)
            done = time.time() - begun
            result = json.loads(one.job_file(job, "attempt-1.result.json").read_text())
            log = one.job_file(job, "attempt-1.log").read_text()
            notes("job", command=command, answer=answer, result=result, accepted=accepted, done=done)
            notes.check(got == code and answer["state"] == state, f"exit code {code} is reported", got=got)
            notes.check(log == output, "the output is in the log", log=log)
            notes.say(f"{' '.join(command)[:40]}: {answer['state']}, wait returned {got}, "
                      f"accepted after {accepted * 1000:.0f} ms, over after {done * 1000:.0f} ms")

        accepted = []
        for i in range(20):
            begun = time.perf_counter()
            job = one.submit("/usr/bin/true")
            accepted.append((time.perf_counter() - begun) * 1000)
            one.ask("wait", job)
        notes("accept_times", ms=accepted)
        notes.say(f"20 submissions: accepted after {statistics.median(accepted):.0f} ms (median), "
                  f"{max(accepted):.0f} ms at most")
        results["accept_ms"] = lab.Series(accepted, "ms")
        stops(one, notes, results)
        full_syncs(one.path / "sync-test", notes, results)

        time.sleep(3)
        before = lab.usage(daemon["pid"])
        begun = time.time()
        most = before[1]
        while time.time() - begun < IDLE_SECONDS:
            time.sleep(min(10, IDLE_SECONDS))
            folder.still_allowed()
            now = lab.usage(daemon["pid"])
            most = max(most, now[1])
            notes("idle", cpu_seconds=now[0], mb=now[1])
        cpu = now[0] - before[0]
        notes.say(f"idle for {time.time() - begun:.0f} s: {cpu * 1000:.2f} ms of CPU time, "
                  f"{now[1]:.1f} MB, at most {most:.1f} MB", cpu_seconds=cpu)
        results["idle"] = {"seconds": round(time.time() - begun), "cpu_ms": round(cpu * 1000, 3), "memory_mb": round(most, 2)}
        notes.check(one.daemon() == daemon, "it is still the same scheduler")

        job = one.submit(one.fake_task, "--seconds", "60")
        one.wait_for(job, "running")
        time.sleep(1)
        before, begun = lab.usage(daemon["pid"]), time.time()
        time.sleep(30)
        now, seconds = lab.usage(daemon["pid"]), time.time() - begun
        share = (now[0] - before[0]) / seconds
        notes.say(f"while one job runs: {share * 100:.2f}% of one core, {now[1]:.1f} MB", share=share)
        results["one_job_running"] = {"share_of_a_core": round(share, 5), "memory_mb": round(now[1], 2)}
        one.ask("cancel", job)
        one.wait_for(job, "cancelled")
        notes("results", idle_and_quick=results)
    finally:
        folder.clean_up()
    return lab.finish(notes, "experiment 1")


if __name__ == "__main__":
    sys.exit(main())
