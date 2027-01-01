"""What has to work before anybody relies on it, tried out with the real program.

    acceptance.py [NUMBER...] [--also PID...]

The machine is a pretended one with 4 GB: sizes are a sixteenth of what they
would be with 64 GB, and other programs, shortages and restarts are claimed.
The jobs are made up, but their memory, processes and signals are real.
"""

import json
import re
import subprocess
import sys
import threading
import time

import lab

GB = 64  # one sixteenth, in MB


def eat(one, gb, *more, cap=None, seconds=120):
    """A task that takes this much for a while. A little less than declared,
    since the process itself needs some, too."""
    mb = round(gb * GB)
    return [one.fake_task, "--mb", str(mb - 12), "--cap-mb", str(round((cap or gb) * GB)), "--seconds", str(seconds),
            *map(str, more)]


def shorter(text, limit=200):
    return text if len(text) < limit else text[:limit] + "..."


def alarms(one, job=None):
    return [a["kind"] for a in one.ask("machine")[1]["alarms"] if job is None or a["job"] == job]


def running(one):
    return sorted(j["job"] for j in one.ask("list")[1]["running"])


def end(one, *jobs):
    for job in jobs:
        one.ask("cancel", job)
    for job in jobs:
        one.ask("wait", job)


def fits_or_waits(one, check):
    """1: what fits starts at once; the rest waits and says how much is missing."""
    begun = time.time()
    small = one.submit(*eat(one, 10), mb=10 * GB)
    big = one.submit(*eat(one, 50), mb=50 * GB)
    one.wait_for(small, "running", limit=5)
    check(time.time() - begun < 5, "the small one runs within seconds", seconds=time.time() - begun)
    time.sleep(3)
    answer = one.status(big)
    # 64 less 10 outside, 9.6 reserve and 10 for the first.
    missing = answer.get("short_by_gb", 0) * 16
    check(answer["state"] == "queued" and re.search(r"[\d.]+ [GM]B of memory are missing", answer["reason"]),
          "the big one waits and says why", reason=answer["reason"])
    check(14.6 < missing < 17.6, "it says how much is missing", missing=missing)
    end(one, small, big)


def two_at_once(one, check):
    """2: of two big ones that come at the same time, only one starts. 20 times."""
    both = 0
    for turn in range(20):
        jobs = []

        def submit():
            jobs.append(one.submit(*eat(one, 30, "--mb-per-sec", 700), mb=30 * GB))

        threads = [threading.Thread(target=submit) for _ in range(2)]
        for thread in threads:
            thread.start()
        for thread in threads:
            thread.join()
        lab.wait_until(lambda: running(one), 10, "one of the two to run")
        end_at = time.time() + 4
        while time.time() < end_at:
            both = max(both, len(running(one)))
            time.sleep(0.2)
        # The one that waits first, so that it does not start in between.
        jobs.sort(key=lambda j: j in running(one))
        end(one, *jobs)
        one.folder.still_allowed()
    check(both == 1, "never both", most=both, turns=20)


def bigger_than_the_machine(one, check):
    """3: what can never fit is refused at once, with the limit."""
    code, answer = one.try_submit(*eat(one, 60), mb=60 * GB)
    check(code == 1 and answer["code"] == "too_large", "refused", answer=answer)
    check("3.4 GB" in answer["message"], "it says what the most is", message=answer["message"])


def others_take_memory(one, check):
    """4: if other programs suddenly use a lot, new jobs wait, and start afterwards."""
    one.claim(outside_mb=40 * GB)
    time.sleep(1.5)
    job = one.submit(*eat(one, 20), mb=20 * GB)
    time.sleep(5)
    answer = one.status(job)
    check(answer["state"] == "queued", "it waits", reason=answer["reason"])
    one.claim(outside_mb=10 * GB)
    one.wait_for(job, "running", limit=6)
    check(True, "it runs as soon as there is room")
    end(one, job)


def the_big_one_gets_its_turn(one, check):
    """5: small ones may go first for a while, but the big one does start."""
    for how in ("passes", "time"):
        if how == "time":
            one.configure('big_job_wait = "2m"')
        old = one.submit(*eat(one, 20, seconds=300), mb=20 * GB)
        one.wait_for(old, "running")
        big = one.submit(*eat(one, 38, seconds=20), mb=38 * GB)
        begun, small = time.time(), []
        every = 3 if how == "passes" else 40
        before, passed = {}, 0
        while one.status(old)["state"] == "running":
            if len(small) < min(60, (time.time() - begun) / every + 1):
                small.append(one.submit(*eat(one, 10, seconds=20), mb=10 * GB))
            for job in small:
                if job not in before and one.status(job)["state"] != "queued":
                    before[job] = time.time() - begun
            # It counts from the beginning again as soon as the job starts.
            passed = max(passed, one.status(big)["passed_over"])
            time.sleep(3)
            one.folder.still_allowed()
        one.wait_for(big, "running", "succeeded", limit=20)
        check(True, f"{how}: the big one starts when the old one is done")
        if how == "passes":
            first = [at for at in before.values() if at < 280]
            check(passed == 5 == len(first), "five went first, no more", passed_over=passed, started=before)
        else:
            late = [at for at in before.values() if at > 125]
            check(before and not late, "after two minutes nobody goes first any more", started=before)
        one.ask("wait", big)
        end(one, *small)


def who_is_stopped(one, check):
    """6 and 7a: the lowest level first, then whoever uses more than it said.
    What may not be stopped never is, and then there is a warning."""
    names = {}
    for name, level, can_stop in (("low", "low", True), ("high", "high", True), ("keep", "low", False),
                                  ("grower", "normal", True), ("normal", "normal", True)):
        more = ["--steady", 5, "--then-mb-per-sec", 40] if name == "grower" else []
        task = eat(one, 5, *more, cap=14 if more else None, seconds=300)
        names[one.submit(*task, mb=5 * GB, can_stop=can_stop, options=["--level", level])] = name
    for job in names:
        one.wait_for(job, "running")
    grower = next(j for j, n in names.items() if n == "grower")
    lab.wait_until(lambda: (one.status(grower).get("used_gb") or 0) * 16 > 10, 40, "one of them to use more than it said")
    one.claim(outside_mb=45 * GB, pressure=2)
    order = []

    def look():
        for job, name in names.items():
            answer = one.status(job)
            if name not in order and answer["memory_stops"]:
                order.append(name)
        return len(order) == 4

    lab.wait_until(look, 120, "four of them to be stopped", every=0.2)
    check(order == ["low", "grower", "normal", "high"], "in the right order", order=order)
    keep = next(j for j, n in names.items() if n == "keep")
    # Four have made room. Now it is not enough again.
    one.claim(outside_mb=51 * GB)
    # Ten seconds to see what the last stop has brought, six to be sure.
    lab.wait_until(lambda: "nobody_to_stop" in alarms(one), 25, "a warning")
    check(one.status(keep)["state"] == "running", "the protected one still runs, and there is a warning")
    check(running(one) == [keep], "nothing else is started")
    one.claim(outside_mb=10 * GB, pressure=1)
    end(one, *names)


def nobody_to_stop(one, check):
    """7: with only protected jobs, or only GPU jobs, nothing is stopped or started."""
    for gpu in (False, True):
        jobs = [one.submit(*eat(one, 8), mb=8 * GB, can_stop=gpu, gpu=gpu) for _ in range(2)]
        for job in jobs:
            one.wait_for(job, "running")
        time.sleep(2)
        one.claim(outside_mb=44 * GB, pressure=2)
        time.sleep(8)
        new = one.submit(*eat(one, 1), mb=GB)
        time.sleep(12)
        what = "GPU jobs" if gpu else "protected jobs"
        check(running(one) == jobs, f"{what}: both still run")
        check(one.status(new)["state"] == "queued", f"{what}: nothing new starts", reason=one.status(new)["reason"])
        machine, status = one.ask("machine")[1], one.ask("status")[1]
        check(machine["alarms"] and status["alarms"], f"{what}: a warning in both answers", alarms=machine["alarms"])
        one.claim(outside_mb=10 * GB, pressure=1)
        one.wait_for(new, "running", limit=60)
        end(one, *jobs, new)


def squeeze(one, job, until=("requeued", "gave_up")):
    """Run short of memory until this job has been stopped, then relax."""
    stops = one.status(job)["memory_stops"]
    one.claim(outside_mb=50 * GB, pressure=2)
    try:
        lab.wait_until(lambda: one.status(job)["memory_stops"] > stops, 40, f"job {job} to be stopped")
    finally:
        one.claim(outside_mb=10 * GB, pressure=1)
    return one.wait_for(job, *until, limit=20)


def again_and_again(one, check):
    """9 and 11: stopped twice, done in the third run. Same number, all logs, and
    nobody is told in between that it runs or is over."""
    one.configure('calm_before_rerun = "10s"\ncalm_before_rerun_second = "20s"')
    job = one.submit("/bin/sh", "-c", 'echo "run $SMARTQUEUE_JOB"; exec "$@"', "x",
                     *eat(one, 10, "--slow-end", 1, seconds=25), mb=10 * GB)
    waiting = subprocess.Popen([one.program, "wait", "--json", str(job)], env=one.env, cwd=one.path,
                               stdout=subprocess.PIPE, text=True)
    for turn in (1, 2):
        one.wait_for(job, "running", limit=60)
        time.sleep(4)
        one.claim(outside_mb=50 * GB, pressure=2)
        lab.wait_until(lambda: one.status(job)["state"] == "stopping", 40, "it to be stopped", every=0.05)
        one.claim(outside_mb=10 * GB, pressure=1)
        states, begun = [], time.time()
        while True:
            answer = one.status(job)
            if not states or states[-1] != answer["state"]:
                states.append(answer["state"])
            if answer["attempt"] == turn + 1 and answer["state"] == "running":
                break
            if answer["state"] == "running" and answer["attempt"] == turn and states != ["running"]:
                check(False, "never `running` between two runs", states=states)
            lab.wait_until(lambda: time.time() - begun < 90, 1, "the next run")
            time.sleep(0.1)
        check(states == ["stopping", "requeued", "running"],
              f"between run {turn} and {turn + 1}: stopping, requeued, then running", states=states,
              seconds=time.time() - begun)
        check(waiting.poll() is None, "whoever waits is not told that it is over")
    code = waiting.wait(60)
    last = json.loads(waiting.stdout.read())
    check(code == 0 and last["state"] == "succeeded", "`wait` returns when it has really ended", answer=last)
    check((last["job"], last["attempt"], last["memory_stops"]) == (job, 3, 2), "same number, third run, two stops")
    logs = [one.job_file(job, f"attempt-{n}.log").read_text() for n in (1, 2, 3)]
    check(all(f":{job}:{n}" in log for n, log in enumerate(logs, 1)), "all three logs can be read", logs=logs)


def three_strikes(one, check):
    """10: stopped three times, then given up."""
    one.configure('calm_before_rerun = "5s"\ncalm_before_rerun_second = "5s"')
    job = one.submit(*eat(one, 10, seconds=300), mb=10 * GB)
    for turn in (1, 2, 3):
        one.wait_for(job, "running", limit=60)
        time.sleep(2)
        answer = squeeze(one, job)
    check(answer["state"] == "gave_up", "given up", reason=answer["reason"])
    check(one.ask("wait", job)[0] == 121, "`wait` says 121")
    time.sleep(10)
    answer = one.status(job)
    check((answer["state"], answer["attempt"]) == ("gave_up", 3), "and never run again")


def exit_codes(one, check):
    """12: a failure is called one, with the code of the command."""
    job = one.submit("/bin/sh", "-c", "exit 7")
    code, answer = one.ask("wait", job)
    check((code, answer["state"], answer["exit_code"]) == (7, "failed", 7), "7 stays 7", answer=answer)


def sent_ten_times(one, check):
    """13: one request sent ten times runs once."""
    marks = one.path / "marks"
    answers = []

    def submit():
        answers.append(one.try_submit("/bin/sh", "-c", f'echo x >> "{marks}"; sleep 2',
                                      options=["--request-id", "the same"]))

    threads = [threading.Thread(target=submit) for _ in range(10)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    jobs = {answer.get("job") for _, answer in answers}
    check(all(code == 0 for code, _ in answers) and len(jobs) == 1, "one number", jobs=list(jobs))
    one.ask("wait", jobs.pop())
    check(marks.read_text() == "x\n", "one run", marks=marks.read_text())


def the_client_goes_away(one, check):
    """14: whoever has waited and is gone can ask again."""
    job = one.submit("/bin/sh", "-c", "sleep 8; exit 5")
    waiting = subprocess.Popen([one.program, "wait", str(job)], env=one.env, cwd=one.path,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(2)
    who = lab.ident(waiting.pid)
    one.folder.remember(waiting.pid, who[0])
    check(one.folder.signal({"pid": waiting.pid, "unique": who[0]}, 9, "end a client"), "the client is gone")
    waiting.wait()
    check(one.status(job)["state"] == "running", "the job does not care")
    check(one.ask("wait", job)[0] == 5, "the next one gets the result")
    check(one.ask("wait", job)[0] == 5, "and so does everybody after that")


def gpu_together(one, check):
    """21: all GPU jobs together stay below the limit."""
    one.claim(outside_mb=8 * GB)
    first = one.submit(*eat(one, 26), mb=26 * GB, gpu=True)
    one.wait_for(first, "running")
    fits = one.submit(*eat(one, 14), mb=14 * GB, gpu=True)
    one.wait_for(fits, "running", limit=5)
    check(True, "26 and 14 GB run together")
    end(one, fits)
    one.wait_for(fits, "cancelled")
    time.sleep(2)
    much = one.submit(*eat(one, 16), mb=16 * GB, gpu=True)
    time.sleep(4)
    answer = one.status(much)
    check(answer["state"] == "queued" and "GPU" in answer["reason"], "16 GB more wait because of the GPU limit",
          reason=answer["reason"])
    end(one, much, first)


def more_than_it_said(one, check):
    """22: a job that uses more than it said is noticed at once."""
    one.claim(outside_mb=8 * GB)
    # Steady for so long that nobody can take the growth for a slow start.
    grow = ["--steady", 60, "--then-mb-per-sec", 5 * GB]
    used = lambda job: (one.status(job).get("used_gb") or 0) * 16
    job = one.submit(*eat(one, 26, *grow, cap=43.5, seconds=150), mb=26 * GB, gpu=True)
    lab.wait_until(lambda: used(job) > 25, 20, "it to have what it asked for", every=0.1)
    begun = time.time()
    while time.time() - begun < 50:
        before = one.status(job), alarms(one)
        if before[0]["peak_gb"] * 16 > 26 or before[1]:
            break
        time.sleep(1)
    check(before[0]["peak_gb"] * 16 <= 26 and not before[1], "as long as it is steady, nothing is said",
          peak=before[0]["peak_gb"] * 16, alarms=before[1])
    lab.wait_until(lambda: used(job) > 26.5, 30, "it to grow", every=0.1)
    check(time.time() - begun > 50, "it was steady before", seconds=time.time() - begun)
    peak = one.status(job)["peak_gb"] * 16
    check(peak > 26, "what it really uses is on record at once", peak=peak)
    try:
        lab.wait_until(lambda: "gpu_over_limit" in alarms(one), 10, "a warning")
    except TimeoutError:
        pass
    check(alarms(one) == ["gpu_over_limit"], "the warning is about the limit for the GPU, and is the only one",
          alarms=one.ask("machine")[1]["alarms"])
    new = one.submit(*eat(one, 1), mb=GB, gpu=True)
    time.sleep(5)
    check(one.status(new)["state"] == "queued", "no more GPU jobs", reason=one.status(new)["reason"])
    check(one.status(job)["state"] == "running", "it is not stopped itself")
    end(one, new, job)

    code, answer = one.try_submit(*eat(one, 26), mb=26 * GB, gpu=True, can_stop=False,
                                  options=["--stop-above", f"{32 * GB} MB"])
    check(code != 0, "a protected job cannot have a limit", answer=answer)
    job = one.submit(*eat(one, 26, *grow, cap=43.5, seconds=150), mb=26 * GB, gpu=True,
                     options=["--stop-above", f"{32 * GB} MB"])
    lab.wait_until(lambda: used(job) > 27, 90, "it to grow", every=0.05)
    begun = time.time()
    lab.wait_until(lambda: one.status(job)["state"] in ("stopping", "gave_up"), 20, "it to be stopped", every=0.02)
    # 27 to 32 GB takes one second at 5 GB a second.
    took = time.time() - begun - 1
    check(took < 2, "asked to end within two seconds", seconds=took)
    answer = one.wait_for(job, "gave_up")
    lines = (one.home / "logs/signals.jsonl").read_text().splitlines()
    sent = [s for s in map(json.loads, lines) if s["sent"] and s["why"].startswith(f"job {job},")]
    check(sent and all(s["signal"] == 15 for s in sent), "nothing was ended by force", signals=sent)
    time.sleep(5)
    check(one.status(job)["attempt"] == 1, "and it does not run again", reason=answer["reason"])


def inside_a_job(one, check):
    """23: a job that submits another one and waits for it gets an error, not a deadlock."""
    script = f'"{one.program}" submit --mem 0.01 --can-stop yes --gpu no -- /usr/bin/true; ' \
             f'"{one.program}" wait --json 2; echo "code $?"'
    job = one.submit("/bin/sh", "-c", script, env=[f"SMARTQUEUE_HOME={one.home}"])
    code, answer = one.ask("wait", job, "--timeout", 20)
    text = one.job_file(job, "attempt-1.log").read_text()
    check(code == 0 and "nested_wait" in text, "refused at once", log=shorter(text, 600))


PARTS = {1: fits_or_waits, 2: two_at_once, 3: bigger_than_the_machine, 4: others_take_memory,
         5: the_big_one_gets_its_turn, 6: who_is_stopped, 7: nobody_to_stop, 9: again_and_again, 10: three_strikes,
         12: exit_codes, 13: sent_ten_times, 14: the_client_goes_away, 21: gpu_together, 22: more_than_it_said,
         23: inside_a_job}


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    chosen = [int(a) for a in args[:also]] or list(PARTS)
    notes = lab.Notes("acceptance")
    folder = lab.Folder(notes, others=map(int, args[also + 1:]))
    try:
        labs = {n: folder.add(lab.SmallMachine(folder, f"n{n}")) for n in chosen}
        folder.watch()
        for number in chosen:
            failures, begun = len(notes.failures), time.time()

            def check(passed, what, number=number, **values):
                return notes.check(passed, f"{number}: {what}", **values)

            one = labs[number]
            one.register()
            try:
                PARTS[number](one, check)
            except (TimeoutError, RuntimeError, KeyError) as error:
                check(False, repr(error), list=one.ask("list")[1], machine=one.ask("machine")[1])
                end(one, *running(one))
            one.unregister()
            passed = len(notes.failures) == failures
            what = " ".join(PARTS[number].__doc__.split())
            notes.say(f"{'passed' if passed else 'FAILED'}  {what}  [{time.time() - begun:.0f} s]")
    except lab.Gone as error:
        notes.check(False, f"ended early: {error}")
    finally:
        folder.clean_up()
    return lab.finish(notes, "acceptance")


if __name__ == "__main__":
    sys.exit(main())
