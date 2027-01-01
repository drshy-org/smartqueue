"""Memory runs out because a job grows. Is the right one stopped, and in time?

    reaction.py [1 2 3 4] [--also PID...]

On a pretended machine with 4 GB, of which others use 1.5: a job grows by 50,
100 and 300 MB a second, five times each, and five times it holds still for a
minute first, as models do. 300 MB a second is about 5 GB a second on a machine
with 64 GB. Beside it runs a job that behaves and must not be stopped. In time
means that the pretended machine still had memory left when the job was gone.
"""

import json
import sys
import time

import lab

TOTAL, OUTSIDE = 4096, 1536
LINE = TOTAL * 15 // 100  # Below this it is dangerous.
MOST = 3700 - OUTSIDE // 4
WAYS = {"50 MB a second": (50, 0), "100 MB a second": (100, 0), "300 MB a second": (300, 0),
        "300 MB a second after a quiet minute": (300, 60)}


def signals(one, job):
    path = one.home / "logs/signals.jsonl"
    lines = map(json.loads, path.read_text().splitlines()) if path.exists() else []
    return [line for line in lines if line["sent"] and line["why"].startswith(f"job {job},")]


def once(one, notes, rate, steady, calm):
    job = one.submit(one.fake_task, "--mb", 100, "--steady", steady, "--then-mb-per-sec", rate,
                     "--cap-mb", MOST, "--seconds", 150, mb=200)
    one.wait_for(job, "running", limit=40)
    supervisor = one.supervisor(job, 1)
    pid = lab.wait_until(lambda: lab.family(supervisor["unique"]), 5, "the task")[0]
    unique = lab.ident(pid)[0]
    others = sum((lab.usage(p) or (0, 0))[1] for p in calm)
    readings = []
    # A growing one is seen every 20 ms from outside.
    while (i := lab.ident(pid)) and i[0] == unique:
        if used := lab.usage(pid):
            readings.append((time.time(), used[1]))
        time.sleep(0.02)
        one.folder.still_allowed()
    gone = time.time()
    crossed = next((at for at, mb in readings if TOTAL - OUTSIDE - others - mb < LINE), None)
    most = max(mb for _, mb in readings)
    answer = lab.wait_until(lambda: (lambda a: a if a.get("state") in ("requeued", "gave_up", "running", "succeeded")
                                     else None)(one.status(job)), 10, "the end of the run")
    one.ask("cancel", job)
    one.ask("wait", job)
    sent = signals(one, job)
    told = sent[0]["at"] / 1000 if sent else None
    stopped = answer.get("memory_stops", 0) == 1
    at_line = next((mb for at, mb in readings if at == crossed), None)
    notes("grown", rate=rate, steady=steady, crossed=crossed, told=told, gone=gone, most=most, at_line=at_line,
          answer=answer, readings=readings[::10])
    left = TOTAL - OUTSIDE - others - most
    return {"stopped": stopped, "in time": stopped and left > 0, "left": left, "told after": told - crossed if told and crossed else None,
            "gone after": gone - crossed if crossed else None,
            "grown meanwhile": most - at_line if at_line else None}


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    chosen = [list(WAYS)[int(n) - 1] for n in args[:also]] or list(WAYS)
    notes = lab.Notes("reaction")
    folder = lab.Folder(notes, others=map(int, args[also + 1:]))
    results = {}
    try:
        one = folder.add(lab.SmallMachine(folder, "one", 'calm_before_rerun = "5s"', outside_mb=OUTSIDE))
        folder.watch()
        one.register()
        for name in chosen:
            rate, steady = WAYS[name]
            turns = []
            for _ in range(5):
                # It came first, takes what it has asked for, and can be stopped.
                calm = one.submit(one.fake_task, "--mb", 180, "--cap-mb", 200, "--seconds", 200, mb=200)
                one.wait_for(calm, "running", limit=40)
                time.sleep(1)
                pids = lab.family(one.supervisor(calm, 1)["unique"])
                # macOS always warns here, so that only the memory decides.
                one.claim(pressure=2)
                turns.append(once(one, notes, rate, steady, pids))
                # The memory of the first is back. Is another one stopped now?
                time.sleep(12)
                answer = one.status(calm)
                notes.check(answer["state"] == "running" and answer["memory_stops"] == 0,
                            f"{name}: nobody else is stopped", answer=answer)
                one.claim(pressure=1)
                one.ask("cancel", calm)
                one.ask("wait", calm)
            notes.check(all(turn["stopped"] for turn in turns), f"{name}: the growing one is stopped", turns=turns)
            results[name] = {
                "stopped": sum(turn["stopped"] for turn in turns), "in time": sum(turn["in time"] for turn in turns),
                **{key: lab.Series([turn[key] for turn in turns if turn[key] is not None],
                                   "MB" if key in ("grown meanwhile", "left") else "s")
                   for key in ("told after", "gone after", "grown meanwhile", "left")}}
            notes.say(f"{name}: " + ", ".join(f"{key} {value}" for key, value in results[name].items()))
    except (lab.Gone, TimeoutError, RuntimeError, KeyError) as error:
        notes.check(False, "came to its end", error=repr(error))
        for job in one.ask("list")[1].get("running", []):
            one.ask("cancel", job["job"], "--force")
            one.ask("wait", job["job"], "--timeout", 30)
    finally:
        folder.clean_up()
    notes("results", **results)
    return lab.finish(notes, "reaction")


if __name__ == "__main__":
    sys.exit(main())
