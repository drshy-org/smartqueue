"""Are the programs that a waiting job is told about really the biggest ones?

    outside.py [--also PID...]

A job waits because other programs are said to use nearly everything. Which ones
it names is not pretended: these are the real programs of this machine. They
are compared with what `ps` and `top` show, whose sizes are those of Activity
Monitor. Then somebody asks 100 times in a row.

Which programs these are is nobody's business, so only sizes are printed and
written down.
"""

import collections
import ctypes
import re
import subprocess
import sys
import time

import lab

UNITS = {"B": 1, "K": 1 << 10, "M": 1 << 20, "G": 1 << 30, "T": 1 << 40}
libc = ctypes.CDLL(None)


def shown(command):
    return subprocess.run(command, capture_output=True, text=True, check=True).stdout.splitlines()


def biggest():
    """Every program with its MB, the biggest first. `ps` says who there is, and
    `top` how much each has: `ps` itself counts what processes share once for
    each. What an app has started counts as a part of it."""
    names = {int(line.split(None, 1)[0]): line.split(None, 1)[1].strip() for line in shown(["/bin/ps", "-axo", "pid=,ucomm="])}
    sizes = collections.Counter()
    for line in shown(["/usr/bin/top", "-l", "1", "-stats", "pid,mem,command"]):
        found = re.match(r"\s*(\d+)\s+(\d+)([BKMGT])", line)
        if found and int(found[1]) in names:
            pid = int(found[1])
            app = libc.responsibility_get_pid_responsible_for_pid(pid)
            sizes[names.get(app, names[pid])] += int(found[2]) * UNITS[found[3]] / 2**20
    # The kernel is not a program.
    del sizes["kernel_task"]
    return sizes


def same(one, other):
    """The one has a long name, the other the first 16 letters of it."""
    return one[:15] == other[:15]


def the_biggest(one, check, job):
    """The three that are named are the three biggest."""
    for turn in range(3):
        before = biggest()
        named = one.status(job).get("outside", [])
        after = biggest()
        if not check(len(named) == 3, "three are named", count=len(named)):
            return
        sizes = []
        for program in named:
            seen = [size for list_ in (before, after) for name, size in list_.items() if same(name, program["name"])]
            sizes.append((program["mb"], [round(s) for s in seen]))
            # They go on working meanwhile.
            check(seen and min(seen) * 0.8 - 50 < program["mb"] < max(seen) * 1.25 + 50, "its size is right",
                  said=program["mb"], shown=seen)
        others = [min(before[name], after[name]) for name in before.keys() & after.keys()
                  if not any(same(name, program["name"]) for program in named)]
        least = min(program["mb"] for program in named)
        check(max(others) < least * 1.25 + 50, "nobody bigger is missing", smallest_named=least, biggest_other=max(others))
        one.notes.say(f"named with {[s[0] for s in sizes]} MB, shown with {[s[1] for s in sizes]}; "
                      f"the biggest of the others has {max(others):.0f} MB")
        time.sleep(6)


def again_and_again(one, check, job):
    """Whoever asks 100 times in a row does not wait 100 times."""
    took, answers = [], []
    for _ in range(100):
        begun = time.monotonic()
        answers.append((begun, str(one.status(job).get("outside"))))
        took.append(time.monotonic() - begun)
    changes = [at for (_, before), (at, now) in zip(answers, answers[1:]) if before != now]
    pauses = [b - a for a, b in zip(changes, changes[1:])]
    check(all(pause > 4.9 for pause in pauses), "a new answer at most every 5 seconds", pauses=pauses)
    slow = sum(t > 0.2 for t in took)
    check(slow <= sum(took) / 5 + 1, "and nobody else waits for one", slow=slow, seconds=sum(took))
    one.notes.say(f"100 answers in {sum(took):.1f} s: {lab.Series(took)}; {slow} of them took longer than 0.2 s")


def main():
    args = sys.argv[1:]
    also = args[args.index("--also") + 1:] if "--also" in args else []
    notes = lab.Notes("outside")
    folder = lab.Folder(notes, others=map(int, also))
    try:
        one = folder.add(lab.SmallMachine(folder, "outside", outside_mb=3000))
        folder.watch()
        one.register()
        job = one.submit("/usr/bin/true", mb=2000)
        lab.wait_until(lambda: one.ask("list")[1]["queued"][0].get("short_by_gb"), 10, "it to wait for memory")
        the_biggest(one, notes.check, job)
        again_and_again(one, notes.check, job)
        one.ask("cancel", job)
    finally:
        folder.clean_up()
    return lab.finish(notes, "outside")


if __name__ == "__main__":
    sys.exit(main())
