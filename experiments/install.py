"""Install it, use it, remove it: is everything as it was before?

    install.py [--also PID...]

`setup` and `uninstall` as people run them, with the real launchd. Only the
home folder is a made-up one, and the name for launchd is one of our test names.
Nothing in the real home folder is touched, and that is checked as well.
"""

import hashlib
import json
import os
import pathlib
import plistlib
import shutil
import signal
import stat
import subprocess
import sys
import time

import lab
from agents import Agent

# What another program may keep in the home folder. It names us, and that is none of our business.
SETTINGS = {"servers": {"other": {"command": "x"}, "smartqueue": {"command": "/opt/mine", "args": ["mcp"]}}}


def tree(root):
    """Every file and folder below, with what is in it and who may read it."""
    found = {}
    for path in sorted(root.rglob("*")):
        what = os.readlink(path) if path.is_symlink() else "folder" if path.is_dir() else \
            hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else "other"
        found[str(path.relative_to(root))] = (what, oct(path.lstat().st_mode))
    return found


def real_home():
    """What an installation would touch if it went to the wrong place."""
    home = pathlib.Path.home()
    agents = home / "Library/LaunchAgents"
    return {"launch agents": sorted(p.name for p in agents.iterdir()) if agents.exists() else None,
            "folder": (home / ".smartqueue").exists()}


class Installed(lab.Lab):
    """Somebody else's home folder, into which it is installed by itself."""

    def __init__(self, folder, name):
        super().__init__(folder, name)
        self.plist.unlink()
        self.user = self.path / "user"
        (self.user / "Library/LaunchAgents").mkdir(parents=True)
        (self.user / "Library/LaunchAgents/other.plist").write_text("not ours")
        (self.user / ".other.json").write_text(json.dumps(SETTINGS))
        # As a package would put it there: a link that stays the same.
        (self.user / "bin").mkdir()
        shutil.copy2(folder.path / "bin/smartqueue", self.user / "bin/smartqueue-0.1")
        (self.user / "bin/smartqueue").symlink_to("smartqueue-0.1")
        self.program = str(self.user / "bin/smartqueue")
        self.home = self.user / ".smartqueue"
        self.plist = self.user / f"Library/LaunchAgents/{self.label}.plist"
        gone = ("SMARTQUEUE_HOME", "SMARTQUEUE_JOB")
        self.env = {**{k: v for k, v in os.environ.items() if k not in gone},
                    "HOME": str(self.user), "SMARTQUEUE_LABEL": self.label}

    def run(self, *args):
        if args[0] == "uninstall":
            self.gather()
        done = subprocess.run([self.program, *map(str, args)], env=self.env, cwd=self.path, capture_output=True,
                              text=True, stdin=subprocess.DEVNULL)
        self.notes("run", args=args, code=done.returncode, out=done.stdout, err=done.stderr)
        return done.returncode, done.stdout + done.stderr


def install(one, check, results):
    """Install, look, use, remove."""
    before = tree(one.user)
    begun = time.time()
    code, said = one.run("setup")
    results["seconds for `setup`"] = round(time.time() - begun, 2)
    check(code == 0 and "a first small job has run" in said, "it installs and tries itself", said=said)
    check(one.registered() and one.daemon(), "launchd runs it")
    after = tree(one.user)
    new = {name.split("/")[0] if name.startswith(".smartqueue") else name for name in after if name not in before}
    check(new == {".smartqueue", f"Library/LaunchAgents/{one.label}.plist"}, "it adds its folder and one file", new=new)
    check(all(after[name] == before[name] for name in before), "and changes nothing else")
    paper = plistlib.loads(one.plist.read_bytes())
    own = one.home / "smartqueue"
    check(paper["ProgramArguments"][0] == str(own) and own.read_bytes() == pathlib.Path(one.program).read_bytes(),
          "launchd starts a copy that nobody writes over", paper=paper)
    check(paper["ProcessType"] == "Interactive" and paper["KeepAlive"] is True, "with the right options")

    # Again, as after an update, while a job runs.
    marks = one.path / "marks"
    job = one.submit("/bin/sh", "-c", 'for i in 1 2 3 4 5 6 7 8; do echo $i >> "$0"; sleep 0.5; done', str(marks), mb=10)
    one.wait_for(job, "running")
    old = one.daemon()
    waits = subprocess.Popen([one.program, "wait", str(job), "--json"], env=one.env, cwd=one.path,
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
    one.folder.remember(waits.pid, lab.ident(waits.pid)[0])
    time.sleep(0.5)
    code, said = one.run("setup")
    check(code == 0 and one.daemon() not in (None, old), "it can be installed again", said=said)
    answer = waits.communicate()[0]
    check(waits.returncode == 0 and json.loads(answer)["state"] == "succeeded", "nor does whoever waits for it",
          code=waits.returncode, answer=answer)
    code, answer = one.ask("wait", job)
    check((code, answer["attempt"], marks.read_text().split()) == (0, 1, list("12345678")), "a job does not notice")
    # What somebody can enter into the settings of another program.
    usual, one.program = one.program, str(own)
    agent = Agent(one)
    check(agent.call("machine")[0], "another program can ask over MCP")
    agent.end()
    one.program = usual

    job = one.submit("/bin/sleep", "300", mb=10)
    waiting = one.submit("/usr/bin/true", mb=10, options=["--request-id", "w"])
    one.ask("wait", waiting)
    code, said = one.run("uninstall", "--yes")
    check(code == 1 and "1 job has not finished" in said and one.daemon(), "not while a job is there", said=said)
    one.ask("cancel", job)
    one.ask("wait", job)
    code, said = one.run("uninstall")
    check(code == 1 and "--yes" in said and one.daemon() and str(one.plist) in said, "it says first what will go",
          said=said)
    code, said = one.run("uninstall", "--yes")
    check(code == 0 and not one.registered(), "it is removed", said=said)
    left = tree(one.user)
    check(left == before, "everything is as it was before",
          more=sorted(set(left) - set(before)), less=sorted(set(before) - set(left)),
          other=[n for n in before if n in left and left[n] != before[n]])
    code, said = one.run("uninstall", "--yes")
    check(code == 0 and "nothing is installed" in said, "a second time does no harm", said=said)


def by_hand(one, check, results):
    """As the README says it: the program is copied into a folder of the user. Then the command goes as well."""
    place = one.user / ".local/bin"
    place.mkdir(parents=True)
    (place / "other").write_text("mine")
    before = tree(one.user)
    command = place / "smartqueue"
    usual, one.program = one.program, str(command)
    shutil.copy2(one.folder.path / "bin/smartqueue", command)
    code, said = one.run("setup")
    check(code == 0, "it is installed", said=said)
    one.ask("wait", one.submit("/usr/bin/true", mb=10))
    code, said = one.run("uninstall")
    check(code == 1 and str(command) in said and command.exists(), "it says first that the command will go", said=said)
    code, said = one.run("uninstall", "--yes")
    check(code == 0 and tree(one.user) == before, "nothing is left, and what is next to it stays", said=said)
    # Now somebody has put something else in its place meanwhile.
    shutil.copy2(one.folder.path / "bin/smartqueue", command)
    code, said = one.run("setup")
    check(code == 0, "it is installed again", said=said)
    command.unlink()
    command.write_text("something else")
    one.program = str(one.home / "smartqueue")
    code, said = one.run("uninstall", "--yes")
    one.program = usual
    check(code == 0 and not one.home.exists() and command.read_text() == "something else" and str(command) in said,
          "what is not certain to be ours stays and is named", said=said)


def keep(one, check, results):
    """The output of the jobs may stay, and so does what others have put there."""
    one.run("setup")
    job = one.submit("/bin/echo", "precious", mb=10)
    one.ask("wait", job)
    (one.home / "notes.txt").write_text("mine")
    code, said = one.run("uninstall", "--keep-logs", "--yes")
    left = sorted(str(p.relative_to(one.home)) for p in one.home.rglob("*") if p.is_file())
    check(code == 0 and f"jobs/{job}/attempt-1.log" in left and "notes.txt" in left, "output and notes are there", left=left)
    known = ("notes.txt", "logs/signals.jsonl", "logs/kept-jobs.jsonl", ".smartqueue")
    odd = [name for name in left if not name.endswith(".log") and name not in known]
    check(not odd, "nothing else is", odd=odd)
    listed = [json.loads(line) for line in (one.home / "logs/kept-jobs.jsonl").read_text().splitlines()]
    check({"job": int(job), "command": ["/bin/echo", "precious"], "state": "succeeded"}.items() <= listed[-1].items(),
          "it says what the output is of", listed=listed)
    check((one.home / f"jobs/{job}/attempt-1.log").read_text() == "precious\n", "the output is whole")
    # And it can be installed again on top of that.
    code, said = one.run("setup")
    check(code == 0 and one.daemon() and "warning" not in said, "it can be installed again", said=said)
    new = one.submit("/usr/bin/true", mb=10)
    check(one.ask("wait", new)[1]["state"] == "succeeded" and int(new) > int(job), "no number is given out twice",
          old=job, new=new)
    code, said = one.run("uninstall", "--yes")
    left = [p.name for p in one.home.rglob("*")]
    check(code == 0 and left == ["notes.txt"], "then the output goes as well", said=said, left=left)


def down(one, check, results):
    """It can also be removed while the scheduler does not run, but not blindly."""
    one.run("setup")
    job = one.submit("/bin/sleep", "300", mb=10)
    one.wait_for(job, "running")
    one.unregister()
    code, said = one.run("uninstall", "--yes")
    check(code == 1 and "1 job has not finished" in said and one.home.exists(), "it looks into the ledger", said=said)
    one.run("setup")
    check(one.status(job)["state"] == "running", "the job is still there")
    one.ask("cancel", job)
    one.ask("wait", job)
    one.unregister()
    code, said = one.run("uninstall", "--yes")
    check(code == 0 and not one.home.exists() and not one.plist.exists(), "then it is removed", said=said)


def deleted(one, check, results):
    """Somebody deletes the program and forgets to remove the rest. That still works, and can be removed."""
    before = tree(one.user)
    one.run("setup")
    program = one.user / "bin/smartqueue-0.1"
    kept = one.path / "kept"
    program.rename(kept)
    time.sleep(3)
    check(one.registered(), "launchd goes on with the one that runs")
    # As after the next login.
    usual, one.program = one.program, str(one.home / "smartqueue")
    one.unregister()
    lab.launchctl("bootstrap", one.label, one.plist)
    one.answering(limit=30)
    code, answer = one.ask("wait", one.submit("/usr/bin/true", mb=10), "--timeout", 20)
    check(answer.get("state") == "succeeded", "also after the next login", answer=answer)
    agent = Agent(one)
    check(agent.call("machine")[0], "other programs still reach it")
    agent.end()
    code, said = one.run("uninstall", "--yes")
    one.program = usual
    kept.rename(program)
    left = tree(one.user)
    check(code == 0 and not one.registered() and left.keys() == before.keys(), "and it can be removed", said=said,
          more=sorted(left.keys() - before.keys()))


def written_over(one, check, results):
    """`cp` puts another version over the program while everything runs. macOS kills what runs from that file."""
    before = tree(one.user)
    one.run("setup")
    program = one.user / "bin/smartqueue-0.1"
    marks = one.path / "marks over"
    job = one.submit("/bin/sh", "-c", 'for i in $(seq 1 40); do echo $i >> "$0"; sleep 0.5; done; exit 4', str(marks), mb=10)
    one.wait_for(job, "running")
    daemon, supervisor = one.daemon(), one.supervisor(job, 1)
    waits = subprocess.Popen([one.program, "wait", str(job)], env=one.env, cwd=one.path, stdin=subprocess.DEVNULL,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    one.folder.remember(waits.pid, lab.ident(waits.pid)[0])
    time.sleep(1)
    # The same content is enough for that.
    subprocess.run(["/bin/cp", str(one.folder.path / "bin/smartqueue"), str(program)], check=True)
    code, said = one.run("status")
    results["exit code of the program that was written over while it ran"] = code
    usual, one.program = one.program, str(one.home / "smartqueue")
    check(one.daemon() == daemon and one.supervisor(job, 1) == supervisor, "the scheduler and its supervisors go on")
    code, answer = one.ask("wait", one.submit("/bin/sh", "-c", "exit 3", mb=10), "--timeout", 20)
    check((code, answer.get("state")) == (3, "failed"), "a new job runs", code=code, answer=answer)
    # As `install` does it.
    program.unlink()
    shutil.copy2(one.folder.path / "bin/smartqueue", program)
    one.program = usual
    code, said = one.run("setup")
    check(code == 0 and one.daemon() not in (None, daemon), "the next update works as always", said=said)
    code, answer = one.ask("wait", job)
    check((code, answer["attempt"], len(marks.read_text().split())) == (4, 1, 40), "the job has not noticed", answer=answer)
    waits.wait()
    code, said = one.run("uninstall", "--yes")
    left = tree(one.user)
    check(code == 0 and left.keys() == before.keys(), "nothing is left", said=said, more=sorted(left.keys() - before.keys()))


# Says that it is a new version, but no scheduler ever starts from it.
BROKEN = """#!/bin/bash
case "$1" in
  version) echo "smartqueue 9.9.9" ;;
  setup) exec -a "$0" "GOOD" "$@" ;;
  *) exit 1 ;;
esac
"""


def interrupted(one, check, results):
    """An update that does not work is cut off and tried again. The version that has worked is not lost."""
    before = tree(one.user)
    one.run("setup")
    own, former = one.home / "smartqueue", one.home / "smartqueue.before"
    good = own.read_bytes()
    broken = one.path / "broken"
    broken.write_text(BROKEN.replace("GOOD", one.program))
    broken.chmod(0o755)

    def begin():
        process = subprocess.Popen([str(broken), "setup"], env=one.env, cwd=one.path, stdin=subprocess.DEVNULL,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        who = {"pid": process.pid, "unique": lab.ident(process.pid)[0]}
        one.folder.remember(**who)
        return process, who

    def cut_off(turn):
        first, who = begin()
        lab.wait_until(lambda: former.exists() and own.read_bytes() == broken.read_bytes(), 20, "the new one to be there")
        time.sleep(4)
        # Ctrl-C would do nothing if we have been started in the background.
        one.folder.signal(who, signal.SIGKILL, "an update is cut off")
        said = first.communicate()[0]
        check("waiting for the scheduler" in said, f"it says that it waits, {turn}", said=said)
        check(former.read_bytes() == good and own.read_bytes() != good, f"both are there afterwards, {turn}")

    cut_off(1)
    cut_off(2)
    # Now it may go on to its end.
    begun = time.time()
    again, who = begin()
    said = again.communicate()[0]
    results["seconds until an update is given up"] = round(time.time() - begun)
    check(again.returncode == 1 and "registered again" in said, "it says that it has failed", said=said)
    check(own.read_bytes() == good and not former.exists(), "the one that has worked is in its place")
    one.answering(limit=30)
    code, answer = one.ask("wait", one.submit("/usr/bin/true", mb=10), "--timeout", 20)
    check(answer.get("state") == "succeeded", "and works", answer=answer)
    # Somebody helps themselves with the former one, so a scheduler answers, but not from the new program.
    cut_off(3)
    by_hand = subprocess.Popen([str(former), "daemon"], env=one.env, cwd=one.path, stdin=subprocess.DEVNULL,
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    who = {"pid": by_hand.pid, "unique": lab.ident(by_hand.pid)[0]}
    one.folder.remember(**who)
    lab.wait_until(lambda: one.daemon() == who, 20, "the one started by hand to answer")
    again, _ = begin()
    said = again.communicate()[0]
    check(again.returncode == 1 and own.read_bytes() == good, "that does not make the new one the one that works", said=said)
    one.folder.signal(who, signal.SIGTERM, "end the one started by hand")
    by_hand.wait()
    one.answering(other_than=who, limit=30)
    # Somebody has locked the program in the Finder, and one more `setup` was cut off.
    (one.home / "smartqueue.tmp.1.0").write_text("half")
    program = one.user / "bin/smartqueue-0.1"
    os.chflags(program, stat.UF_IMMUTABLE)
    code, said = one.run("setup")
    os.chflags(program, 0)
    odd = [p.name for p in one.home.iterdir() if p.name.startswith("smartqueue.") and p.name != "smartqueue.sock"]
    check(code == 0 and not odd, "a locked program can be installed, and nothing half-done is left", said=said, odd=odd)
    code, said = one.run("uninstall", "--yes")
    left = tree(one.user)
    check(code == 0 and left == before, "nothing is left", said=said, more=sorted(left.keys() - before.keys()))


def refused(one, check, results):
    """Whoever makes a mistake is told, and nothing half-done stays."""
    before = tree(one.user)
    usual = dict(one.env)
    del one.env["SMARTQUEUE_LABEL"]
    code, said = one.run("setup")
    check(code == 1 and "name of its own" in said, "another folder needs another name", said=said)
    one.env["SMARTQUEUE_LABEL"] = "com.example.nobody"
    for verb in ("setup", "uninstall"):
        code, said = one.run(verb)
        check(code == 1 and "must begin with" in said, f"{verb}: nobody else's name is ever used", said=said)
    one.env.update(usual)
    code, said = one.run("setup", "--everything")
    check(code == 2 and "unexpected --everything" in said, "what is not known is not ignored", said=said)
    check(tree(one.user) == before, "nothing is there")


def failed_update(one, check, results):
    """An update that cannot be done leaves the old one at work."""
    one.run("setup")
    job = one.submit("/bin/sleep", "2", mb=10)
    agents = one.user / "Library/LaunchAgents"
    # Stands for everything that can go wrong at this point, such as a full disk.
    agents.chmod(0o555)
    try:
        code, said = one.run("setup")
    finally:
        agents.chmod(0o755)
    check(code == 1, "it says that it has failed", said=said)
    results["what a failed update says"] = said.replace(str(one.user), "HOME").replace(one.label, "LABEL").strip()
    folder_is_watched = one.folder.guard.poll() is None
    check(folder_is_watched, "nobody but us has touched it")
    check(one.registered() and one.daemon(), "the scheduler that has worked before still does", said=said)
    one.run("setup")
    one.ask("wait", job, "--timeout", 30)
    one.run("uninstall", "--yes")


def half_removed(one, check, results):
    """What somebody has left in the folder is not in the way, and a removal that fails leaves something that works."""
    one.run("setup")
    job = one.submit("/bin/echo", "precious", mb=10)
    one.ask("wait", job)
    # Finder leaves this in every folder that somebody has looked at.
    (one.home / "jobs/.DS_Store").write_text("x")
    code, said = one.run("uninstall", "--keep-logs", "--yes")
    results["removal with a file of the Finder"] = code, said.splitlines()[-1].replace(str(one.user), "HOME")
    check(code == 0, "it is removed", said=said)
    # Now one that really cannot be done.
    one.run("setup")
    one.ask("wait", one.submit("/bin/echo", "precious", mb=10))
    (one.home / "logs").chmod(0o555)
    code, said = one.run("uninstall", "--yes")
    (one.home / "logs").chmod(0o755)
    check(code == 1 and "logs" in said, "it says what is in the way", said=said)
    lab.wait_until(one.daemon, 20, "the scheduler to be back")
    code, answer = one.ask("wait", one.submit("/usr/bin/true", mb=10), "--timeout", 20)
    check(answer.get("state") == "succeeded", "then it still works", answer=answer)
    check(one.ask("reload")[0] == 0, "with its settings")
    one.run("uninstall", "--yes")
    check(not one.home.exists(), "and it can be removed later")


def both(one, delay):
    """Two of them, the second a little later. What each of them has said."""
    def begin():
        return subprocess.Popen([one.program, "setup"], env=one.env, cwd=one.path, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    first = begin()
    time.sleep(delay)
    second = begin()
    said = [p.communicate()[0] for p in (first, second)]
    codes = [first.returncode, second.returncode]
    one.notes("both", codes=codes, said=said, delay=delay)
    return codes, said


def twice(one, check, results):
    """Two setups at the same time: what one has done stays."""
    for delay in (0, 0, 0.1, 0.5, 1.5):
        codes, said = both(one, delay)
        check(codes == [0, 0] and one.registered() and one.daemon(), f"both work, {delay} s apart", codes=codes,
              said=said)
    code, said = one.run("uninstall", "--yes")
    check(code == 0 and not one.home.exists() and not one.registered(), "and it can be removed", said=said)


def in_use(one, check, results):
    """A folder that is full of other things is left alone."""
    documents = one.user / "Documents"
    (documents / "logs").mkdir(parents=True)
    (documents / "logs/diary.txt").write_text("mine")
    (documents / "ledger.xlsx").write_text("ten years")
    (documents / "config.toml").write_text('title = "my project"')
    before = tree(one.user)
    one.env["SMARTQUEUE_HOME"] = str(documents)
    code, said = one.run("setup")
    check(code == 1 and "in use for something else" in said and not one.registered(), "it is not installed there",
          said=said)
    code, said = one.run("uninstall", "--yes")
    check(code == 0 and "nothing is installed" in said, "there is nothing to remove", said=said)
    check(tree(one.user) == before, "nothing has been touched")
    del one.env["SMARTQUEUE_HOME"]


def second(one, check, results):
    """Two installations: the second comes and goes, and the first does not notice."""
    before = tree(one.user)
    one.run("setup")
    daemon = one.daemon()
    usual = dict(one.env)
    one.env.update(SMARTQUEUE_HOME=str(one.user / "second"), SMARTQUEUE_LABEL=one.label + ".second")
    try:
        codes = [one.run("setup")[0], one.run("uninstall", "--yes")[0]]
    finally:
        lab.launchctl("bootout", one.label + ".second")
    known = lab.launchctl("print", one.label + ".second").returncode == 0
    check(codes == [0, 0] and not known and not (one.user / "second").exists(), "the second comes and goes", codes=codes)
    one.env.clear()
    one.env.update(usual)
    check(one.registered() and one.daemon() == daemon, "the first goes on")
    code, said = one.run("uninstall", "--yes")
    check(code == 0 and tree(one.user) == before, "everything is as it was before", said=said)


def main():
    args = sys.argv[1:]
    notes = lab.Notes("install")
    folder = lab.Folder(notes, others=map(int, args[1:] if args[:1] == ["--also"] else args))
    parts = (install, by_hand, keep, down, deleted, written_over, interrupted, refused, failed_update, half_removed, twice, in_use, second)
    results, real = {}, real_home()
    try:
        labs = {part: folder.add(Installed(folder, part.__name__)) for part in parts}
        folder.watch()
        for part in parts:
            failures = []

            def check(passed, what, **values):
                if not notes.check(passed, f"{part.__name__}: {what}", **values):
                    failures.append(what)

            try:
                part(labs[part], check, results)
            except (TimeoutError, RuntimeError, KeyError, OSError) as error:
                check(False, f"came to its end: {error!r}")
                if not pathlib.Path(labs[part].program).exists():
                    labs[part].program = str(folder.path / "bin/smartqueue")
            what = " ".join(part.__doc__.split())
            notes.say(f"{'FAILED' if failures else 'passed'}  {part.__name__}: {what}")
            for job in labs[part].ask("list")[1].get("running", []):
                labs[part].ask("cancel", job["job"])
                labs[part].ask("wait", job["job"], "--timeout", 30)
    finally:
        folder.clean_up()
    notes.check(real_home() == real, "the real home folder is as it was", before=real, after=real_home())
    notes("results", **results)
    for name, value in results.items():
        print(f"{name}: {value}")
    return lab.finish(notes, "install")


if __name__ == "__main__":
    sys.exit(main())
