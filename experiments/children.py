"""Stop jobs that have started all kinds of processes. Is anything left?

    children.py [--turns N] [KIND...] [--also PID...]

Every kind is stopped 20 times. Who belongs to a job is worked out here from who
has created whom, not taken from the scheduler.
"""

import json
import os
import subprocess
import sys
import threading
import time

import lab
from exp3 import node

POOL = """
import multiprocessing, sys, time
def work(n):
    end = time.time() + 300
    while time.time() < end: time.sleep(0.05)
if __name__ == '__main__':
    multiprocessing.set_start_method(sys.argv[1])
    with multiprocessing.Pool(3) as pool: pool.map(work, range(3))
"""
CLUSTER = """
const { spawn, fork } = require('child_process');
if (process.argv[1] === 'child') setInterval(() => {}, 1000);
else {
  const again = ['-e', 'setInterval(() => {}, 1000)'];
  spawn(process.execPath, again, { stdio: 'ignore' });
  spawn(process.execPath, again, { stdio: 'ignore', detached: true }).unref();
  spawn('/bin/sh', ['-c', 'sleep 300; true'], { stdio: 'ignore' });
  setTimeout(() => process.exit(0), 300000);
}
"""
PACK = "/usr/bin/gzip -c < /dev/zero > /dev/null"


def kinds(one, folder):
    """Name -> command, how many processes at least, whether it has to be killed."""
    script = folder.path / "pool.py"
    script.write_text(POOL)
    known = {
        "own session": ([one.fake_task, "--children", 3, "--setsid", "--seconds", 300], 4, False),
        "ignores the request": ([one.fake_task, "--children", 2, "--ignore-term", "--seconds", 300], 3, True),
        "shell": (["/bin/sh", "-c", "sleep 300 & (sleep 300 | cat) & (trap '' HUP; exec sleep 300) & wait"], 4, False),
        "zsh": (["/bin/zsh", "-c", "sleep 300 & sleep 300 | cat; true"], 4, False),
        "python, spawned": (["/usr/bin/python3", script, "spawn"], 4, False),
        "python, forked": (["/usr/bin/python3", script, "fork"], 4, False),
        "busy programs": (["/bin/sh", "-c", f"{PACK} & {PACK} & wait"], 3, False),
    }
    if program := node():
        known["node"] = ([program, "-e", CLUSTER], 4, False)
    return {name: ([str(part) for part in command], *rest) for name, (command, *rest) in known.items()}


def readable(pids):
    """Whose environment can be read, by the name of the program."""
    found = {}
    for pid in pids:
        shown = subprocess.run(["/bin/ps", "-Ewwo", "command=", "-p", str(pid)], capture_output=True, text=True).stdout
        if program := os.path.basename(lab.program(pid)):
            found[program] = "SMARTQUEUE_JOB=" in shown
    return found


def stop_again_and_again(one, name, command, at_least, stubborn, turns, notes, results):
    seconds, returned, left, seen = [], [], 0, {}
    for turn in range(turns):
        one.folder.still_allowed()
        job = one.submit(*command, mb=100)
        one.wait_for(job, "running")
        supervisor = one.supervisor(job, 1)
        lab.wait_until(lambda: len(lab.family(supervisor["unique"])) >= at_least, 20, f"{name}: all processes")
        time.sleep(0.3)
        family = lab.family(supervisor["unique"])
        everyone = {pid: i[0] for pid in family if (i := lab.ident(pid))}
        if turn == 0:
            seen = readable(everyone)
        begun = time.time()
        one.ask("cancel", job)

        def alive():
            return [pid for pid, unique in everyone.items() if (i := lab.ident(pid)) and i[0] == unique]

        waiting = subprocess.Popen([one.program, "wait", "--json", str(job)], env=one.env, cwd=one.path,
                                   stdout=subprocess.PIPE, text=True)
        try:
            lab.wait_until(lambda: not alive(), 30, f"{name}: everything to end")
            seconds.append(time.time() - begun)
        except TimeoutError:
            pass
        answer = json.loads(waiting.communicate(timeout=60)[0])
        returned.append(time.time() - begun)
        rest = alive() + lab.family(supervisor["unique"])
        left += bool(rest)
        notes("stopped", kind=name, turn=turn, job=job, processes=everyone, left=rest, answer=answer)
        notes.check(not rest and answer["state"] == "cancelled", f"{name}: nothing is left", left=rest,
                    state=answer["state"])
    results[name] = {"stopped": turns, "something was left": left, "processes": len(everyone),
                     "until all are gone": lab.Series(seconds), "until `wait` returns": lab.Series(returned),
                     "environment can be read": seen}
    if not stubborn:
        notes.check(max(seconds, default=99) < 10, f"{name}: nobody had to be killed", longest=max(seconds, default=99))
    notes.say(f"{name}: {turns} times, {len(everyone)} processes each, something left {left} times; "
              f"gone after {results[name]['until all are gone']}")


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    chosen, others = args[:also], list(map(int, args[also + 1:]))
    turns = 20
    if chosen[:1] == ["--turns"]:
        turns, chosen = int(chosen[1]), chosen[2:]
    notes = lab.Notes("children")
    folder = lab.Folder(notes, others=others)
    results = {}
    try:
        one = folder.lab("one")
        folder.watch()
        one.register()
        threads = []
        all_kinds = kinds(one, folder)
        notes.check(set(chosen) <= set(all_kinds), "these kinds exist", chosen=chosen, all=list(all_kinds))
        for name, what in all_kinds.items():
            if chosen and name not in chosen:
                continue

            def run(name=name, what=what):
                try:
                    stop_again_and_again(one, name, *what, turns, notes, results)
                except (lab.Gone, TimeoutError, RuntimeError, KeyError, ValueError) as error:
                    notes.check(False, f"{name}: came to its end", error=repr(error))

            threads.append(threading.Thread(target=run))
        try:
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
        except BaseException:
            # Nothing may be handed in while everything is put away.
            folder.interrupted = True
            for thread in threads:
                if thread.ident:
                    thread.join()
            raise
        for part in ("running", "queued"):
            for job in one.ask("list")[1].get(part, []):
                one.ask("cancel", job["job"], "--force")
                one.ask("wait", job["job"], "--timeout", 30)
    finally:
        folder.clean_up()
    notes("results", **results)
    return lab.finish(notes, "children")


if __name__ == "__main__":
    sys.exit(main())
