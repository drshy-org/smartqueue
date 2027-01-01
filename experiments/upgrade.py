"""Does any job notice when another version of the program takes over?

    upgrade.py --older FOLDER [PART...] [--also PID...]

FOLDER has the release programs of an older version, built the same way as the
ones that are tested. Each change is done as `setup` does it: launchd forgets
the scheduler, the program is replaced, launchd is told of it again. Every
second change goes back to the older version.

  story     jobs that have ended, run, wait and are being stopped, while the
            newer version takes over, the older one again, and the newer one
  starts    8 changes while jobs are handed in and start
  stopped   6 changes while jobs are stopped
  ends      8 changes while jobs end
  between   the program has been replaced, but the older scheduler still runs
  clients   a session of an agent and a command that wait during the change, and
            afterwards talk to the other version
  shares    jobs with shares and a kind, and settings that only the newer
            version knows, while the older one takes over and the newer one again
  setup     the same with `setup` itself, in a made-up home folder, and with
            settings that go back to an even older version
  busy      what somebody meets who does not wait for a quiet moment: `setup`
            while jobs run and end, others wait in their order, somebody waits
            for each of them, and there are 100 old ones

As in `acceptance.py`, the machine is a pretended one, except for the last two. How
often a job has run is not taken from the scheduler: each one adds a line to a
file twice a second.
"""

import contextlib
import filecmp
import hashlib
import json
import pathlib
import random
import shutil
import signal
import sqlite3
import subprocess
import sys
import threading
import time

import lab
from acceptance import alarms
from agents import Agent, still
from install import Installed, tree
from recovery import beats, crash

# What `wait` ends with if it is not the code of the command.
CODES = {"succeeded": 0, "cancelled": 120, "interrupted": 122}


def other(version):
    return "newer" if version == "older" else "older"


def agree(here, there):
    """Two versions say the same. One may have more to say than the other, or show sizes with more digits."""
    both = here.keys() & there.keys()
    close = lambda a, b: abs(a - b) <= 0.01 if isinstance(a, float) and isinstance(b, float) else a == b
    return bool(both) and all(close(here[key], there[key]) for key in both)


class TwoVersions:
    """Its program is a link, as a package manager leaves it. A change lets it lead to another file."""

    def lay_out(self, link, name, older):
        self.link, self.versions = link, self.path / "versions"
        self.seen = {}
        for version, programs in (("older", older), ("newer", self.folder.path / "bin")):
            (self.versions / version).mkdir(parents=True)
            shutil.copy2(programs / name, self.versions / version / "smartqueue")
        self.point_to("older")

    def point_to(self, version):
        new = self.link.with_name("link.new")
        new.symlink_to(self.versions / version / "smartqueue")
        new.replace(self.link)
        self.version = version

    def version_of(self, who):
        """Of a living process, by the file that it runs."""
        ident = lab.ident(who["pid"])
        if not ident or ident[0] != who["unique"]:
            return "gone"
        key, program = (who["pid"], who["unique"]), lab.program(who["pid"])
        if not program:
            # `setup` has taken the file away since then. The process still runs from it.
            return self.seen.get(key, "from a file that is gone")
        program = pathlib.Path(program)
        if program.parent != self.home.resolve():
            return program.parent.name
        # `setup` has put a copy there.
        same = [v for v in ("older", "newer") if filecmp.cmp(program, self.versions / v / "smartqueue", shallow=False)]
        self.seen[key] = same[0] if same else "another one"
        return self.seen[key]


class Updated(TwoVersions, lab.SmallMachine):
    def __init__(self, folder, name, older):
        self.older = older
        super().__init__(folder, name, 'calm_before_rerun = "5s"')

    def choose_program(self):
        self.claim()
        self.lay_out(self.path / "smartqueue", "pretend", self.older)
        return self.link

    def change(self, version, away=0.0, may_refuse=False):
        """Returns since when and until when no scheduler was there, or None if
        the new one says that it cannot read what the one before has written.
        `away`: so many seconds more than it takes."""
        self.unregister()
        gone = time.time()
        self.point_to(version)
        time.sleep(away)

        def registered():
            # Just after it has forgotten a job, launchd may refuse it.
            return lab.launchctl("bootstrap", self.label, self.plist).returncode == 0

        lab.wait_until(registered, 10, "launchd to take it again", every=0.4)

        def answered():
            code, answer = self.ask("machine")
            return answer if code == 0 or answer.get("code") == "daemon_too_old" else None

        answer = lab.wait_until(answered, 30, "the scheduler to answer")
        there = time.time()
        refuses = "code" in answer
        found = None if refuses else self.version_of(self.daemon())
        self.notes("change", lab=self.name, to=version, found=found, seconds=round(there - gone, 3), answer=answer)
        if refuses and may_refuse:
            return None
        if found != version:
            raise RuntimeError(f"the {version} version does not run: {answer if refuses else found}")
        return gone, there


class InstalledTwice(TwoVersions, Installed):
    def __init__(self, folder, name, older):
        super().__init__(folder, name)
        (self.user / "bin/smartqueue-0.1").unlink()
        self.lay_out(self.user / "bin/smartqueue", "smartqueue", older)


class InstalledByHand(InstalledTwice):
    """The program is a file, over which another one is installed, as docs/install.md says."""

    def lay_out(self, link, name, older):
        link.unlink()
        super().lay_out(link, name, older)

    def point_to(self, version):
        subprocess.run(["/usr/bin/install", self.versions / version / "smartqueue", self.link], check=True)
        self.version = version

    def change(self, version):
        """Returns what it has said if it has not worked."""
        self.point_to(version)
        code, said = self.run("setup")
        return said if code or self.version_of(self.daemon()) != version else None


class Cast:
    """The jobs of one scheduler: how they were handed in, and what they leave behind."""

    def __init__(self, one, check):
        self.one, self.check = one, check
        self.sent, self.jobs, self.ended = {}, {}, {}
        self.others = self.known()

    def known(self):
        answer = self.one.ask("list", "--limit", 200)[1]
        return {j["job"] for part in ("running", "queued", "finished") for j in answer[part]}

    def marks(self, name):
        return self.one.path / f"marks {name}"

    def send(self, name):
        """For the first time, or the same request once more. None if nobody has answered."""
        count, code, stubborn, facts = self.sent[name]
        command = beats(self.marks(name), count, code)
        if stubborn:
            command[2] = f"trap '' TERM; {command[2]}"
        facts = {"mb": 10, **facts, "options": ["--request-id", name, *facts.get("options", ())]}
        code, answer = self.one.try_submit(*command, **facts)
        if code and answer["code"] not in ("daemon_down", "starting", "no_answer"):
            raise RuntimeError(f"{name} is not taken: {answer}")
        return None if code else answer["job"]

    def submit(self, name, count, code=0, stubborn=False, **facts):
        """It runs for half as many seconds. `stubborn`: it takes no notice of SIGTERM."""
        self.sent[name] = (count, code, stubborn, facts)
        self.jobs[name] = lab.wait_until(lambda: self.send(name), 60, f"{name} to be taken")
        return self.jobs[name]

    def start(self, name, *args, **facts):
        self.one.wait_for(self.submit(name, *args, **facts), "running")
        return self.one.supervisor(self.jobs[name], 1)

    def runs(self, name):
        """What each run has written, in this order. Two at once would be more than two."""
        found = []
        for line in self.marks(name).read_text().splitlines() if self.marks(name).exists() else []:
            marker, beat = line.split()
            run = int(marker.rsplit(":", 1)[1])
            if not found or found[-1][0] != run:
                found.append((run, []))
            found[-1][1].append(int(beat))
        return found

    def ends(self, name, state, begun=1):
        """It ends as it should, and its last run is a whole one. `begun`: how many there were."""
        count, own = self.sent[name][:2]
        code, answer = self.one.ask("wait", self.jobs[name], "--timeout", 120)
        self.check((answer.get("state"), code) == (state, CODES.get(state, own)), f"{name}: it has {state}",
                   code=code, answer=answer)
        runs = self.runs(name)
        whole = runs and (state == "cancelled" or runs[-1][1] == list(range(1, count + 1)))
        self.check(whole and len(runs) == begun and runs[-1][0] == answer.get("attempt"),
                   f"{name}: begun {begun} times, and not cut off", runs=runs, answer=answer)
        self.ended[name] = still(self.one.status(self.jobs[name])), runs

    def compare(self):
        """What is over is over, everything is known, and no request leads to a second job."""
        one, version = self.one, self.one.version
        for name, job in self.jobs.items():
            self.check(self.send(name) == job, f"{version}: the request for {name} is known")
        time.sleep(1)
        for name, (before, runs) in self.ended.items():
            now = still(one.status(self.jobs[name]))
            self.check(agree(before, now), f"{version}: {name}: how it has ended is still known", before=before, now=now)
            self.check(self.runs(name) == runs, f"{version}: {name}: it does not run again", runs=self.runs(name))
        self.check(self.known() == self.others | set(self.jobs.values()), f"{version}: no job is missing, and none is new",
                   known=self.known(), jobs=self.jobs)
        odd = [a for a in alarms(one) if a.startswith(("ledger", "scheduler", "fault", "unsettled", "config"))]
        self.check(not odd and not list(one.home.glob("ledger.broken-*")), f"{version}: the ledger is taken as it is",
                   alarms=one.ask("machine")[1]["alarms"])

    def goes_on(self, supervisors):
        """Each of them still runs, for the first time, with the supervisor that it had."""
        for name, (who, version) in supervisors.items():
            answer = self.one.status(self.jobs[name])
            self.check((answer.get("state"), answer.get("attempt"), self.one.version_of(who)) == ("running", 1, version),
                       f"{self.one.version}: {name}: it goes on", supervisor=self.one.version_of(who), answer=answer)


def ledger(one):
    return {path.name: hashlib.sha256(path.read_bytes()).hexdigest() for path in one.home.glob("ledger.db*")
            if not path.name.endswith("-shm")}


def gpu_slots(one):
    return one.ask("machine")[1]["gpu"]["slots"]


def story(one, check):
    """Jobs in every state, while the newer version takes over, the older one again, and the newer one."""
    cast = Cast(one, check)
    cast.submit("over", 1)
    cast.submit("over with 7", 1, 7)
    cast.start("cancelled long ago", 100)
    one.ask("cancel", cast.jobs["cancelled long ago"])
    for name, state in (("over", "succeeded"), ("over with 7", "failed"), ("cancelled long ago", "cancelled")):
        cast.ends(name, state)

    supervisors = {name: (cast.start(name, *how, **facts), "older") for name, how, facts in (
        ("long", (180,), {}), ("on the GPU", (180,), {"gpu": True}), ("ends with 7", (24, 7), {}))}
    crash(one, cast.start("alone", 24, can_stop=False), "only the supervisor")
    crash(one, cast.start("alone, may run again", 24, 9), "only the supervisor")
    # There is no room for these two yet, and only for one of them later.
    one.claim(outside_mb=2000)
    cast.submit("waits", 3, mb=2500)
    cast.submit("waits as well", 3, 6, mb=2500)
    cast.start("stubborn", 100, stubborn=True)
    # Each version has its own idea of how many are safe.
    slots = {"older": gpu_slots(one)}
    time.sleep(1)
    one.ask("cancel", cast.jobs["stubborn"])
    one.wait_for(cast.jobs["stubborn"], "stopping")

    one.change("newer")
    slots["newer"] = gpu_slots(one)
    seen = one.status(cast.jobs["stubborn"])["state"]
    check(seen == "stopping", "what was being stopped is still being stopped", state=seen)
    cast.goes_on(supervisors)
    for name in ("alone", "alone, may run again"):
        answer = one.status(cast.jobs[name])
        check((answer["state"], answer["attempt"]) == ("running", 1), f"{name}: it goes on", answer=answer)
    cast.compare()
    cast.ends("stubborn", "cancelled")
    for name in ("waits", "waits as well"):
        check(one.status(cast.jobs[name])["state"] == "queued" and not cast.runs(name), f"{name}: it does")
    one.claim(outside_mb=640)
    cast.ends("waits", "succeeded")
    cast.ends("waits as well", "failed")
    cast.ends("ends with 7", "failed")
    # Nobody knows its exit code any more.
    cast.ends("alone", "interrupted")
    cast.ends("alone, may run again", "failed", begun=2)
    del supervisors["ends with 7"]
    cast.submit("by the newer one", 1, 3)
    cast.ends("by the newer one", "failed")
    supervisors["long, by the newer one"] = cast.start("long, by the newer one", 40, 4), "newer"
    one.claim(outside_mb=2000)
    cast.submit("waits for the older one", 3, 5, mb=2500)

    written = one.change("older", may_refuse=True)
    if written:
        one.notes.say("the older version goes on with what the newer one has written")
        cast.goes_on(supervisors)
        check(gpu_slots(one) == slots["older"], "the older one lets as many GPU jobs run as before", before=slots)
        check(one.status(cast.jobs["waits for the older one"])["state"] == "queued", "waits for the older one: it does")
        cast.compare()
        one.claim(outside_mb=640)
        cast.ends("waits for the older one", "failed")
        cast.submit("by the older one", 1, 2)
        cast.ends("by the older one", "failed")
    else:
        one.notes.say("the older version says that it cannot read what the newer one has written")
        before = ledger(one)
        code, answer = one.try_submit("/usr/bin/true", mb=10)
        check(code != 0 and answer["code"] == "daemon_too_old", "it takes no job, and says why", answer=answer)
        one.claim(outside_mb=640)
        time.sleep(5)
        check(ledger(one) == before and not cast.runs("waits for the older one"), "it changes nothing, and starts nothing")
        check(all(one.version_of(who) == version for who, version in supervisors.values()), "the jobs go on")

    one.change("newer")
    if written:
        cast.goes_on({name: supervisors[name] for name in ("long", "on the GPU")})
    else:
        cast.ends("waits for the older one", "failed")
    cast.compare()
    check(gpu_slots(one) == slots["newer"], "as many GPU jobs may run as before", before=slots,
          now=one.ask("machine")[1]["gpu"])
    cast.ends("long, by the newer one", "failed")
    cast.ends("long", "succeeded")
    cast.ends("on the GPU", "succeeded")
    cast.compare()


def starts(one, check):
    """The change comes while jobs are handed in and start."""
    cast = Cast(one, check)
    moments = {"not handed in": 0, "not begun": 0, "begun": 0}
    for turn in range(8):
        one.folder.still_allowed()
        names = [f"{turn}, code {n}" for n in range(5)]
        failed = []

        def hand_in(n):
            try:
                cast.submit(names[n], 3, n, gpu=n == 4)
            except (TimeoutError, RuntimeError) as error:
                failed.append(repr(error))

        threads = [threading.Thread(target=hand_in, args=(n,)) for n in range(5)]
        for thread in threads:
            thread.start()
        # Mostly early: if the machine has nothing else to do, all have begun after a few hundredths of a second.
        time.sleep(0.25 * random.random() ** 3)
        for name in names:
            begun = name in cast.jobs and one.job_file(cast.jobs[name], "attempt-1.start.json").exists()
            moments["begun" if begun else "not begun" if name in cast.jobs else "not handed in"] += 1
        one.change(other(one.version), away=random.choice((0, random.uniform(0, 1))))
        for thread in threads:
            thread.join()
        check(not failed, "whoever has got no answer is taken with the same request", failed=failed)
        for n, name in enumerate(names):
            cast.ends(name, "failed" if n else "succeeded")
    cast.compare()
    one.notes.say(f"starts: {moments} when the change began")
    check(moments["not begun"] > 0 and moments["begun"] > 0, "the changes came at the right moments", moments=moments)


def stopped(one, check):
    """The change comes while jobs are stopped, by somebody or because memory is short."""
    cast = Cast(one, check)
    caught = 0
    for turn in range(6):
        one.folder.still_allowed()
        obeys, stubborn, again = (f"{turn}, {what}" for what in ("obeys", "stubborn", "short of memory"))
        families = {}
        for name, count, how in ((obeys, 200, False), (stubborn, 200, True), (again, 10, turn % 2 == 0)):
            supervisor = cast.start(name, count, 7, stubborn=how)
            families[name] = [supervisor["pid"], *lab.family(supervisor["unique"])]
        time.sleep(1)
        who = {pid: lab.ident(pid) for family in families.values() for pid in family}
        one.ask("test-stop", cast.jobs[again])
        for name in (obeys, stubborn):
            one.ask("cancel", cast.jobs[name])
        time.sleep(random.uniform(0, 1.5))
        caught += sum(one.status(cast.jobs[name])["state"] == "stopping" for name in families)
        # Twice, once in each direction, whoever takes no notice would have to be
        # ended by force while no scheduler is there.
        one.change(other(one.version), away=12 if turn in (2, 5) else 0)
        seen = {name: set() for name in families}

        def look():
            for name, states in seen.items():
                states.add(one.status(cast.jobs[name])["state"])
            return "cancelled" in seen[obeys] and "cancelled" in seen[stubborn]

        lab.wait_until(look, 40, "both to be cancelled", every=0.1)
        check(seen[obeys] | seen[stubborn] <= {"stopping", "cancelled"}, "cancelled: nothing else is ever said", seen=seen)
        left = [pid for name in (obeys, stubborn) for pid in families[name] if who[pid] and lab.ident(pid) == who[pid]]
        check(not left, "cancelled: nothing of them is left", left=[(pid, lab.program(pid)) for pid in left])
        cast.ends(obeys, "cancelled")
        cast.ends(stubborn, "cancelled")
        cast.ends(again, "failed", begun=2)
        answer = one.status(cast.jobs[again])
        check(answer["memory_stops"] == 1, "stopped because of memory: that has been counted once", answer=answer)
    cast.compare()
    one.notes.say(f"stopped: {caught} of 18 jobs were being stopped when the change began")
    check(caught >= 6, "the changes came at the right moments", caught=caught)


def ends(one, check):
    """The change comes while jobs end, and most of all while no scheduler is there."""
    cast = Cast(one, check)
    moments = {"before": 0, "meanwhile": 0, "after": 0}
    for turn in range(8):
        one.folder.still_allowed()
        names = [f"{turn}, code {n}" for n in range(6)]
        for n, name in enumerate(names):
            cast.start(name, 4, n)
            time.sleep(0.1)
        lab.wait_until(lambda: any(len(marks) == 4 for _, marks in cast.runs(names[0])), 20, "the first to end soon")
        time.sleep(random.uniform(0, 0.8))
        gone, there = one.change(other(one.version), away=random.uniform(0, 0.8))
        for n, name in enumerate(names):
            cast.ends(name, "failed" if n else "succeeded")
            at = one.job_file(cast.jobs[name], "attempt-1.result.json").stat().st_mtime
            moments["before" if at < gone else "meanwhile" if at < there else "after"] += 1
    cast.compare()
    one.notes.say(f"ends: {moments} the time without a scheduler")
    check(moments["meanwhile"] > 0, "the changes came at the right moments", moments=moments)


def between(one, check):
    """The program has been replaced, and nobody has run `setup` yet: the older scheduler starts newer supervisors."""
    cast = Cast(one, check)
    supervisors = {"before": (cast.start("before", 60, 7), "older, removed")}
    daemon = one.daemon()
    one.point_to("newer")
    # Package managers take the older one away.
    (one.versions / "older").rename(one.versions / "older, removed")
    supervisors["after"] = cast.start("after", 60, 8), "newer"
    check(one.version_of(daemon) == "older, removed" and one.daemon() == daemon, "the older scheduler goes on")
    code, answer = one.ask("settings")
    check(code == 0 or answer["code"] == "version_mismatch", "it says if the older one cannot answer", answer=answer)
    cast.goes_on(supervisors)
    cast.submit("ends at once", 2, 3)
    cast.ends("ends at once", "failed")
    for name, stubborn in (("obeys", False), ("stubborn", True)):
        cast.start(name, 100, stubborn=stubborn)
        time.sleep(1)
        one.ask("cancel", cast.jobs[name])
        cast.ends(name, "cancelled")
    # Now launchd starts the newer one, without anybody having asked for it.
    crash(one, daemon, "the older scheduler, whose program is gone")
    check(one.version_of(one.answering(other_than=daemon)) == "newer", "the newer one takes over")
    cast.goes_on(supervisors)
    cast.compare()
    cast.ends("before", "failed")
    cast.ends("after", "failed")


def clients(one, check):
    """Whoever waits goes on waiting with the other version, and so does a session."""
    cast = Cast(one, check)
    for version in ("older", "newer"):
        with Agent(one) as session:
            talk(one, session, version, cast, check)
    cast.compare()


def columns(path):
    with contextlib.closing(sqlite3.connect(f"file:{path}?mode=ro", uri=True)) as db:
        return {table: {row[1] for row in db.execute(f"PRAGMA table_info({table})")} for table in ("jobs", "attempts")}


def shares(one, check):
    """What the older version does not know: shares, kinds, and first values that somebody has written down."""
    cast = Cast(one, check)
    cast.start("from before", 120, 4, gpu=True)
    before = columns(one.home / "ledger.db")
    one.change("newer")
    kept, now = one.home / "ledger.before-upgrade.db", columns(one.home / "ledger.db")
    # The older one may already have all that is in there now.
    check(all(now[table] >= before[table] for table in now), "nothing is taken out of the ledger", before=before, now=now)
    check(kept.exists() and columns(kept) == before if now != before else not kept.exists(),
          "the ledger was copied before it was changed, and only then", kept=kept.exists())
    check("shares" in now["jobs"], "now it has room for shares")
    found = one.status(cast.jobs["from before"])
    check(found.get("shares") == {"gpu": 50}, "a GPU job from before has the usual share", answer=found)

    # As somebody writes them who spells everything out.
    one.configure('calm_before_rerun = "5s"\nlog_keep = "24h"\ngpu_share_default = 50\n\n[shares]\ngpu = 100\n')
    cast.start("half", 120, 5, gpu=True, options=["--share", "gpu=50", "--kind", "work"])
    # The third one has to wait.
    cast.submit("third", 2, 6, gpu=True, options=["--share", "gpu=30", "--kind", "work"])
    time.sleep(2)
    answer = one.status(cast.jobs["third"])
    check(answer["state"] == "queued" and "gpu" in answer["reason"].lower(), "a third one has to wait", answer=answer)
    supervisors = {"from before": (one.supervisor(cast.jobs["from before"], 1), "older"),
                   "half": (one.supervisor(cast.jobs["half"], 1), "newer")}

    one.change("older")
    cast.goes_on(supervisors)
    # Closed settings would show here: the older one would start nothing.
    cast.submit("by the older one", 2, 3)
    cast.ends("by the older one", "failed")
    check(one.status(cast.jobs["third"])["state"] == "queued", "the older one lets the third one wait, too")

    one.change("newer")
    cast.goes_on(supervisors)
    for name, share in (("from before", 50), ("half", 50), ("third", 30)):
        answer = one.status(cast.jobs[name])
        check(answer.get("shares") == {"gpu": share}, f"{name}: its share is still known", answer=answer)
    check(one.status(cast.jobs["half"]).get("kind") == "work", "its kind as well")
    one.ask("cancel", cast.jobs["from before"])
    cast.ends("from before", "cancelled")
    cast.ends("third", "failed")
    one.ask("cancel", cast.jobs["half"])
    cast.ends("half", "cancelled")


def talk(one, session, version, cast, check):
    """A session of this version waits while the other one takes over, and then goes on with that."""
    who = {"pid": session.process.pid, "unique": lab.ident(session.process.pid)[0]}
    name = f"waited for, {version}"
    cast.start(name, 20, 7)
    job = cast.jobs[name]
    waiting = session.begin("tools/call", name="wait", arguments={"job": job, "timeout_secs": 50})
    command = subprocess.Popen([one.program, "wait", "--json", str(job)], env=one.env, cwd=one.path, text=True,
                               stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    lab.wait_until(lambda: one.ask("machine")[1]["clients_waiting"] == 2, 5, "both to wait")
    one.change(other(version))
    said = json.loads(command.communicate(timeout=30)[0])
    result = session.answer(waiting, 60)["result"]
    also = json.loads(result["content"][0]["text"])
    check((command.returncode, said.get("state"), said.get("attempt")) == (7, "failed", 1),
          f"{version}: the command goes on with the other one", code=command.returncode, said=said)
    check(not result["isError"] and also.get("exit_code") == 7, f"{version}: so does the session", said=also)

    check(one.version_of(who) == version, f"{version}: the session is still the same")
    fine, answer = session.call("submit", command=["/bin/sh", "-c", "echo said; exit 6"], cwd=str(one.path), need_gb=0.01,
                                can_stop=True, uses_gpu=False, request_id=f"from the {version} session")
    check(fine, f"{version}: the {one.version} scheduler takes a job of the session", answer=answer)
    cast.others.add(answer["job"])
    fine, answer = session.call("wait", job=answer["job"])
    check(fine and (answer["state"], answer["exit_code"], answer["last_lines"]) == ("failed", 6, ["said"]),
          f"{version}: and the session hears how it has ended", answer=answer)
    fine, answer = session.call("wait", job=job, timeout_secs=50, limit=60)
    check(fine and (answer["state"], answer["exit_code"]) == ("failed", 7), f"{version}: it can wait again", answer=answer)
    cast.ends(name, "failed")
    for tool, arguments in (("status", {"job": job}), ("list", {}), ("machine", {})):
        here = still(one.ask(tool, *arguments.values())[1])
        there = still(session.call(tool, **arguments)[1])
        check(agree(here, there), f"{version}: `{tool}` says the same to the session", here=here, there=there)


def with_setup(one, check):
    """`setup` of one version over the other, there and back, while jobs run. Then nothing is left of either."""
    before = tree(one.user)

    def setup(version):
        one.point_to(version)
        code, said = one.run("setup")
        check(code == 0 and one.version_of(one.daemon()) == version, f"the {version} one is installed", said=said)

    setup("older")
    # As an earlier version has written it, and what somebody has made of it.
    file, own = one.home / "config.toml", "calm_before_rerun = \"5s\"\n# keep this\n"
    mine = (lab.HERE.parent / "src/testdata/config-older.toml").read_text()
    mine = mine.replace("#keep_days = 30", "keep_days = 60 # as agreed").replace("\n# --- Folders", f"{own}\n# --- Folders")
    file.write_text(mine)
    check(one.ask("reload")[0] == 0, "it takes the settings")
    before_that = one.home / "config.before-upgrade.toml"
    cast = Cast(one, check)
    cast.submit("over", 1, 7)
    cast.ends("over", "failed")
    supervisors = {name: (cast.start(name, *how), "older") for name, how in
                   (("long", (60, 8)), ("ends with 5", (10, 5)))}
    cast.goes_on(supervisors)
    new = None
    for version in ("newer", "older", "newer"):
        setup(version)
        cast.goes_on(supervisors)
        cast.compare()
        now = file.read_text()
        if new is None:
            new = now
            check(before_that.read_text() == mine and now != mine, "the comments are new, and the old file is kept")
            check("#log_max = \"50 MB\"" in now and "#log_keep = \"24h\"" in now and "100 MB" not in now,
                  "they name what is new", now=now)
            check(own in now and "\nkeep_days = 60 # as agreed\n" in now, "what somebody has written stays", now=now)
        check(now == new and before_that.read_text() == mine, "after that nobody touches it again", now=now)
        check(one.ask("machine")[1]["config"]["changed"] is False, "nobody has to reload")
        if version == "newer":
            answer = one.ask("settings")[1]
            chosen = {s["name"]: s["value"] for s in answer["settings"] if s["from"] == "file"}
            check((answer["answered_by"], chosen) == ("scheduler", {"calm_before_rerun": "5s", "keep_days": 60}),
                  "the settings are the same", answer=answer)
        if supervisors.pop("ends with 5", None):
            cast.ends("ends with 5", "failed")
        name = f"after {len(cast.jobs) - 2} changes"
        cast.submit(name, 2, 3)
        cast.ends(name, "failed")
    cast.ends("long", "failed")
    cast.compare()
    code, said = one.run("uninstall", "--yes")
    left = tree(one.user)
    check(code == 0 and not one.registered() and left.keys() == before.keys(), "it can be removed, and nothing is left",
          said=said, more=sorted(left.keys() - before.keys()), less=sorted(before.keys() - left.keys()))


class Waiting:
    """Commands that wait for jobs, and what each of them has to end with."""

    def __init__(self, one, check, cast):
        self.one, self.check, self.cast = one, check, cast
        self.all, self.many = [], 0

    def begin(self, name, code, *options):
        command = subprocess.Popen([self.one.program, "wait", str(self.cast.jobs[name]), *options], env=self.one.env,
                                   cwd=self.one.path, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        self.all.append((name, f"by the {self.one.version} one {' '.join(options)}", command, code))
        self.many += 1

    def go_on(self, names):
        """Nobody has stopped waiting for these, unless it was to give up after a while."""
        gone = [(name, how, command.returncode) for name, how, command, code in self.all
                if name in names and code != 124 and command.poll() is not None]
        self.check(not gone, f"{self.one.version}: whoever waits goes on waiting", gone=gone)

    def end(self, only=None):
        ending, wrong = [w for w in self.all if only in (None, w[0])], []
        for name, how, command, code in ending:
            said = command.communicate(timeout=60)
            if command.returncode != code:
                wrong.append((name, how, code, command.returncode, said))
        self.all = [w for w in self.all if w not in ending]
        self.check(not wrong, f"{only or 'all others'}: whoever waited ends with the code of the job", wrong=wrong)


def turn(one, cast, check, versions, usual=None):
    """Everything goes on at once while each of these versions takes over. Then what waits has its turn. Returns
    the order in which it has begun. That is not always the one that `list` has shown, because those who submit
    take turns, so it is compared with what is `usual` without any change."""
    waiting, name = Waiting(one, check, cast), lambda what: f"{' '.join(versions) or 'none'}, {what}"
    alone, last = ["--share", "turns=1"], 10 + 30 * len(versions)
    # Whoever waits for more than a minute looks whether the scheduler still answers, and that may be the older one.
    long = 170 if versions == ("older",) else last + 20
    supervisors = {}
    for what, count, code, gpu, options in (("holds the others up", last, 4, False, alone),
                                            ("long", long, 9, False, ()), ("on the GPU", last + 10, 0, True, ())):
        supervisors[name(what)] = cast.start(name(what), count, code, gpu=gpu, options=options), one.version
    queue = [name(f"waits {n}") for n in range(7)]
    for n, who in enumerate(queue):
        level = {2: "low", 3: "high"}.get(n, "normal")
        cast.submit(who, 2, 11 + n, options=[*alone, "--level", level, "--by", "one" if n % 3 else "another"])
    given_up = queue[5]
    for who in (*supervisors, *queue):
        code = 120 if who == given_up else cast.sent[who][1]
        waiting.begin(who, code)
        waiting.begin(who, code, "--json")
    in_order = lambda: [j["job"] for j in one.ask("list", "--limit", 200)[1]["queued"]]
    order = in_order()
    check(sorted(order) == sorted(cast.jobs[who] for who in queue), "all of them wait", order=order)
    cast.goes_on(supervisors)
    short = name("ends meanwhile")
    cast.start(short, 4, 5)
    waiting.begin(short, 5)
    waiting.begin(name("long"), 124, "--timeout", "5")
    lab.wait_until(lambda: one.ask("machine")[1]["clients_waiting"] == waiting.many, 10, "all to wait")

    def give_up():
        one.ask("cancel", cast.jobs[given_up])
        waiting.end(given_up)
        # It has never run.
        cast.ended[given_up] = still(one.status(cast.jobs[given_up])), []
        order.remove(cast.jobs[given_up])

    took = []
    for version in versions:
        begun = time.time()
        said = one.change(version)
        took.append(round(time.time() - begun, 1))
        check(said is None, f"the {version} one is installed", said=said)
        cast.goes_on(supervisors)
        now = in_order()
        check(now == order, f"{version}: the others wait in the same order", before=order, now=now)
        waiting.go_on({*supervisors, *(who for who in queue if cast.jobs[who] in order)})
        if version == versions[0] and given_up not in cast.ended:
            give_up()
        waiting.begin(name("long"), 9)
    if not versions:
        give_up()
    check(not any(cast.runs(who) for who in queue), f"{one.version}: none of those that wait has begun")
    for who in (short, *queue, *supervisors):
        if who != given_up:
            cast.ends(who, "failed" if cast.sent[who][1] else "succeeded")
    begun = [who for who in queue if who != given_up]
    begun.sort(key=lambda who: lab.sealed(one.job_file(cast.jobs[who], "attempt-1.start.json"))["started_at"])
    begun = [queue.index(who) for who in begun]
    check(usual in (None, begun), f"{one.version}: they begin in the usual order", usual=usual, begun=begun)
    for who in supervisors:
        load = one.status(cast.jobs[who]).get("load_of_run") or {}
        check(load.get("incomplete", False) == bool(versions), f"{who}: it is said whether all of it was seen", load=load)
    waiting.end()
    one.notes.say(f"busy, {' and '.join(versions) or 'no change'}: {waiting.many} waited, `setup` took {took} s")
    return begun


def busy(one, check):
    """`setup` while jobs run and end, others wait in their order, somebody waits for each, among 100 old ones."""
    said = one.change("older")
    check(said is None, "the older one is installed", said=said)
    file = one.home / "config.toml"
    own = ['calm_before_rerun = "5s"', "# keep this", "keep_days = 60 # as agreed", "[shares]", "turns = 1"]
    text = (lab.HERE.parent / "src/testdata/config-older.toml").read_text()
    text = text.replace("#keep_days = 30", own[2]).replace("\n# --- Folders", f"\n{own[0]}\n{own[1]}\n# --- Folders")
    file.write_text(f"{text}\n{own[3]}\n{own[4]}\n")
    chosen = lambda: [line for line in file.read_text().splitlines() if line in own]
    written = chosen()
    check(sorted(written) == sorted(own), "all of that is in there", written=written)
    check(one.ask("reload")[0] == 0, "it takes the settings")

    old = [one.submit("/bin/sh", "-c", f"echo {n}; exit {n % 4}", mb=10, options=["--by", str(n % 5)]) for n in range(100)]
    for job in old:
        one.ask("wait", job, "--timeout", 120)
    details = random.sample(old, 20)

    def past():
        known = {j["job"]: j for j in one.ask("list", "--limit", 200)[1]["finished"]}
        return ({job: known.get(job) for job in old}, {job: one.status(job) for job in details},
                {job: one.ask("logs", job)[1].get("last_lines") for job in details})

    before = past()
    check(all(before[0].values()) and all(j["exit_code"] == n % 4 for n, j in enumerate(before[0].values())),
          "the old ones are known", odd=[job for job, facts in before[0].items() if not facts])
    cast = Cast(one, check)
    usual = None
    for versions in ((), ("newer", "older", "newer"), ("older",), ("newer",)):
        one.folder.still_allowed()
        usual = turn(one, cast, check, versions, usual)
        cast.compare()
        now = past()
        odd = [job for here, there in zip(before, now) for job in here if not (
            agree(here[job], there[job]) if isinstance(here[job], dict) else here[job] == there[job])]
        check(not odd, f"{one.version}: the old ones are as they were", odd=odd)
        check(chosen() == written and one.ask("machine")[1]["config"]["changed"] is False,
              f"{one.version}: what somebody has written in the settings stays, and counts", now=chosen())
        check(not alarms(one), f"{one.version}: nothing to complain about", alarms=one.ask("machine")[1]["alarms"])


PARTS = {"story": story, "starts": starts, "stopped": stopped, "ends": ends, "between": between, "clients": clients,
         "shares": shares, "setup": with_setup, "busy": busy}
KINDS = {"setup": InstalledTwice, "busy": InstalledByHand}


def main():
    args = sys.argv[1:]
    also = args.index("--also") if "--also" in args else len(args)
    args, others = args[:also], args[also + 1:]
    if len(args) < 2 or args[0] != "--older":
        print(__doc__)
        return 2
    older, chosen = pathlib.Path(args[1]).expanduser().resolve(), args[2:] or list(PARTS)
    notes = lab.Notes("upgrade")
    for name in ("smartqueue", "pretend"):
        same = (older / name).read_bytes() == (lab.BUILD / name).read_bytes()
        notes.check(not same, f"{older / name} is another version")
    folder = lab.Folder(notes, others=map(int, others))
    try:
        labs = {name: folder.add(KINDS.get(name, Updated)(folder, name, older)) for name in chosen}
        folder.watch()

        def run(name):
            failures, begun, one = [], time.time(), labs[name]

            def check(passed, what, **values):
                if not notes.check(passed, f"{name}: {what}", **values):
                    failures.append(what)
                return passed

            try:
                if name not in KINDS:
                    one.register()
                PARTS[name](one, check)
            except Exception as error:
                check(False, f"came to its end: {error!r}", list=one.ask("list")[1], machine=one.ask("machine")[1])
            for job in [j["job"] for part in ("running", "queued") for j in one.ask("list")[1].get(part, [])]:
                one.ask("cancel", job, "--force")
                one.ask("wait", job, "--timeout", 30)
            what = " ".join(PARTS[name].__doc__.split())
            notes.say(f"{'FAILED' if failures else 'passed'}  {name}: {what}  [{time.time() - begun:.0f} s]")

        threads = [threading.Thread(target=run, args=(name,)) for name in chosen]
        for thread in threads:
            thread.start()
        try:
            for thread in threads:
                thread.join()
        except BaseException:
            folder.interrupted = True
            for thread in threads:
                thread.join()
            raise
    finally:
        folder.clean_up()
    return lab.finish(notes, "upgrade")


if __name__ == "__main__":
    sys.exit(main())
