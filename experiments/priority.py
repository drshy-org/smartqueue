"""Do jobs get as much of the processor as what is started in a terminal?

    priority.py [--also PID...]

macOS holds back what launchd starts in the background. The same small program
is started in four ways: from a terminal, by launchd as it is by default, by
launchd as `Interactive`, and as a job of a scheduler that is registered the
way `setup` does it. It asks `ps` for its own priority and then compiles
SQLite, two files at a time. How long that takes is only for comparison: it
depends on what else the machine is doing.
"""

import json
import os
import pathlib
import plistlib
import subprocess
import sys
import time

import lab

# Told where to write, what to compile, and how often.
WORKER = r"""
import json, os, resource, subprocess, sys, time
out, source, rounds = sys.argv[1], sys.argv[2], int(sys.argv[3])
def look(*pids):
    said = subprocess.run(["/bin/ps", "-o", "pri=,nice=", "-p", ",".join(map(str, pids))], capture_output=True, text=True)
    return [[int(n) for n in line.split()] for line in said.stdout.splitlines()]
time.sleep(2)
found = {"at rest": look(os.getpid())[0], "at work": []}
begun = time.time()
for _ in range(rounds):
    both = [subprocess.Popen(["/usr/bin/cc", "-O2", "-w", "-c", source, "-o", f"{out}.{i}.o"]) for i in (1, 2)]
    time.sleep(3)
    found["at work"] += look(*(p.pid for p in both))
    found["compiled"] = [p.wait() for p in both] == [0, 0] and found.get("compiled", True)
found["seconds"] = round(time.time() - begun, 2)
used = resource.getrusage(resource.RUSAGE_CHILDREN)
found["processor seconds"] = round(used.ru_utime + used.ru_stime, 2)
with open(out + ".new", "w") as file: json.dump(found, file)
os.rename(out + ".new", out)
"""
ROUNDS = 8


def sqlite():
    """Every build of the program has fetched it."""
    cargo = pathlib.Path(os.environ.get("CARGO_HOME", pathlib.Path.home() / ".cargo"))
    found = sorted(cargo.glob("registry/src/*/libsqlite3-sys-*/sqlite3/sqlite3.c"))
    if not found:
        raise SystemExit("SQLite is not there: build the program first")
    return str(found[-1])


class Program(lab.Lab):
    """Something that launchd starts once."""

    def __init__(self, folder, name, command, **options):
        super().__init__(folder, name)
        self.plist.write_bytes(plistlib.dumps({
            "Label": self.label, "ProgramArguments": command, "RunAtLoad": True, **options,
            "StandardOutPath": str(self.log), "StandardErrorPath": str(self.log)}))

    def start(self):
        done = lab.launchctl("bootstrap", self.label, self.plist)
        if done.returncode != 0:
            raise RuntimeError(f"launchd refused: {done.stderr}")


def main():
    if os.nice(0):
        # zsh does that to whatever is started with `&`.
        sys.exit("this shell has a lower priority itself, so it is nothing to compare with")
    others = [int(p) for p in sys.argv[2:]] if sys.argv[1:2] == ["--also"] else []
    notes = lab.Notes("priority")
    folder = lab.Folder(notes, others)
    source = sqlite()

    def command(name):
        return [sys.executable, "-c", WORKER, str(folder.path / f"{name}.json"), source, str(ROUNDS)]

    def result(name, limit=600):
        path = folder.path / f"{name}.json"

        def check():
            folder.still_allowed()
            return path.exists()
        lab.wait_until(check, limit, name, every=0.5)
        found[name] = json.loads(path.read_text())
        notes("found", how=name, **found[name])
        one = {**found[name], "at work": sorted({tuple(look) for look in found[name]["at work"]})}
        notes.say(f"{name:12} priority and nice {one['at rest']}, of the compiler {one['at work']}, "
                  f"{one['seconds']} s, {one['processor seconds']} s of processor time")

    found = {}
    by_default = folder.add(Program(folder, "default", command("default")))
    interactive = folder.add(Program(folder, "interactive", command("interactive"), ProcessType="Interactive"))
    scheduler = folder.lab("scheduler")
    # As `setup` registers it: nothing holds it back.
    paper = plistlib.loads(scheduler.plist.read_bytes())
    del paper["Nice"]
    scheduler.plist.write_bytes(plistlib.dumps(paper))
    try:
        folder.watch()
        subprocess.Popen(command("terminal"), stdin=subprocess.DEVNULL)
        result("terminal")
        for one in (by_default, interactive):
            one.start()
            result(one.name)
            one.unregister()
        scheduler.register()
        job = scheduler.submit(*command("job"), mb=1500)
        result("job")
        code, _ = scheduler.ask("wait", job)
        notes.check(code == 0, "the job has succeeded", code=code)
        notes.check(all(one["compiled"] for one in found.values()), "everything was compiled")
        usual = found["terminal"]["at rest"]
        notes.check(found["interactive"]["at rest"] == usual, "`Interactive` is as good as a terminal", found=found)
        notes.check(found["job"]["at rest"] == usual, "and so is a job", found=found)
    except lab.Gone as why:
        notes.check(False, "it ran to the end", why=str(why))
    finally:
        folder.clean_up()
    return lab.finish(notes, "priority")


if __name__ == "__main__":
    sys.exit(main())
