"""The same jobs one after the other, and handed to the queue all at once.

The jobs are made up. They take as much memory as a mix of real ones would, on
a pretended machine with a sixteenth of everything, and hold it for a while.
They do not compute, so this shows what waiting for memory costs, not how fast
several real jobs are that have to share the processor.
"""

import statistics
import subprocess
import sys
import threading
import time

import lab

# On a machine with 64 GB: gigabytes and seconds, in the order they come in.
BATCH = [(20, 15), (3, 5), (8, 10), (3, 5), (8, 10), (20, 15), (3, 5), (8, 10), (3, 5), (3, 5), (8, 10), (3, 5)]
SCALE = 64
ROUNDS = 3


def task(one, gb, seconds):
    return [one.fake_task, "--mb", str(gb * SCALE - 10), "--cap-mb", str(gb * SCALE), "--seconds", str(seconds)]


def one_by_one(one):
    begun = time.time()
    waits = []
    for gb, seconds in BATCH:
        waits.append(time.time() - begun)
        subprocess.run(task(one, gb, seconds), check=True, capture_output=True)
        one.folder.still_allowed()
    return waits, time.time() - begun


def together(one):
    begun = time.time()
    came = {}
    for gb, seconds in BATCH:
        came[one.submit(*task(one, gb, seconds), mb=gb * SCALE)] = time.time()
    lowest, most, over = [1e9], [0], threading.Event()

    def watch():
        while not over.wait(0.3):
            answer = one.ask("machine")[1]
            running = one.ask("list")[1].get("running", [])
            lowest[0] = min(lowest[0], answer.get("available_gb", 1e9))
            most[0] = max(most[0], len(running))

    watcher = threading.Thread(target=watch)
    watcher.start()
    waits, answers = [], []
    try:
        for job, at in came.items():
            one.ask("wait", job)
            one.folder.still_allowed()
            answers.append(one.status(job))
            started = lab.sealed(one.job_file(job, "attempt-1.start.json"))["started_at"] / 1000
            waits.append(max(0, started - at))
        total = time.time() - begun
    finally:
        over.set()
        watcher.join()
    return waits, total, answers, lowest[0], most[0]


def main():
    notes = lab.Notes("together")
    folder = lab.Folder(notes, others=map(int, [a for a in sys.argv[1:] if a != "--also"]))
    results = {"one by one": ([], []), "together": ([], [])}
    try:
        one = folder.add(lab.SmallMachine(folder, "one"))
        folder.watch()
        one.register()
        for turn in range(ROUNDS):
            waits, total = one_by_one(one)
            notes("batch", how="one by one", turn=turn, waits=waits, total=total)
            results["one by one"][0].extend(waits)
            results["one by one"][1].append(total)
            waits, total, answers, lowest, most = together(one)
            notes("batch", how="together", turn=turn, waits=waits, total=total, lowest_gb=lowest, most=most,
                  answers=answers)
            results["together"][0].extend(waits)
            results["together"][1].append(total)
            notes.check(all(a["state"] == "succeeded" and a["attempt"] == 1 for a in answers),
                        "every job ran once and to its end")
            notes.check(lowest >= 0.55, "the memory that was to stay free did stay free", lowest_gb=lowest)
            notes.say(f"round {turn + 1}: up to {most} jobs at a time, at least {lowest * 16:.1f} of 64 GB free")
        for how, (waits, totals) in results.items():
            notes.say(f"{how}: all done after {statistics.median(totals):.0f} s; a job waited "
                      f"{statistics.median(waits):.0f} s in the middle, {max(waits):.0f} s at most",
                      waits=waits, totals=totals)
    except (lab.Gone, TimeoutError, RuntimeError) as error:
        notes.check(False, f"ended early: {error}")
    finally:
        folder.clean_up()
    return lab.finish(notes, "together")


if __name__ == "__main__":
    sys.exit(main())
