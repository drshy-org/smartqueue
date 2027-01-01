"""What the experiments share: a throwaway folder, a launchd job of its own,
and a careful way to end processes.

Everything lives in one new folder below ~/Library/Caches. Signals go only to
processes that are on the list of what we have started ourselves, and only
through the same checks that the program itself uses. At the end every signal
is gone through once more, whoever has sent it.
"""

import collections
import ctypes
import hashlib
import json
import os
import pathlib
import plistlib
import secrets
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import threading
import time

CACHES = pathlib.Path.home() / "Library/Caches"
BUILD = pathlib.Path(os.environ.get("CARGO_TARGET_DIR", CACHES / "smartqueue-build")) / "release"
PROGRAMS = ("smartqueue", "fake-task", "guard", "signal-ours", "pretend")
READINGS = pathlib.Path(os.environ.get("LAB_READINGS", CACHES / "smartqueue-lab"))
DOMAIN = f"gui/{os.getuid()}"
F_FULLFSYNC = 51
HERE = pathlib.Path(__file__).resolve().parent

libproc = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)


class Gone(Exception):
    pass


def ident(pid):
    """The id of a living process that no other process ever gets, or None."""
    buffer = ctypes.create_string_buffer(56)
    got = libproc.proc_pidinfo(pid, 17, ctypes.c_uint64(0), buffer, 56)
    return struct.unpack_from("QQ", buffer, 16) if got >= 32 else None


def coalition(pid):
    """The group that macOS keeps a process in. Children cannot leave it."""
    buffer = ctypes.create_string_buffer(40)
    got = libproc.proc_pidinfo(pid, 20, ctypes.c_uint64(0), buffer, 40)
    return struct.unpack_from("Q", buffer)[0] if got == 40 else None


def sealed(path):
    """Read one of the files that carry a checksum. The program checks it."""
    return json.loads(path.read_text())["value"]


def seal(value):
    """The same the other way round, for lists that are wrong on purpose. The
    order of the keys counts: a value that was read keeps the one it had."""
    text = json.dumps(value, separators=(",", ":"), ensure_ascii=False)
    total = 0xCBF29CE484222325
    for byte in text.encode():
        total = (total ^ byte) * 0x100000001B3 % 2**64
    return json.dumps({"sum": total, "value": value})


def started_at(pid):
    buffer = ctypes.create_string_buffer(136)
    if libproc.proc_pidinfo(pid, 3, ctypes.c_uint64(0), buffer, 136) != 136:
        return None
    seconds, micros = struct.unpack_from("QQ", buffer, 120)
    return seconds + micros / 1e6


def usage(pid):
    """CPU seconds and memory in MB."""
    buffer = ctypes.create_string_buffer(296)
    if libproc.proc_pid_rusage(pid, 4, buffer) != 0:
        return None
    user, system = struct.unpack_from("QQ", buffer, 16)
    footprint = struct.unpack_from("Q", buffer, 16 + 7 * 8)[0]
    return (user + system) * 125 / 3 / 1e9, footprint / 2**20


def most_memory(pid):
    """The most memory in MB that a process has ever had."""
    buffer = ctypes.create_string_buffer(296)
    if libproc.proc_pid_rusage(pid, 4, buffer) != 0:
        return None
    return struct.unpack_from("Q", buffer, 16 + 28 * 8)[0] / 2**20


def all_pids():
    buffer = (ctypes.c_int * 8192)()
    count = libproc.proc_listallpids(buffer, ctypes.sizeof(buffer))
    return [p for p in buffer[:count] if p > 0]


def family(root):
    """Living descendants of a process, found by who created whom."""
    parents = {p: i for p in all_pids() if (i := ident(p))}
    ours = {root}
    found = []
    for pid, (unique, parent) in sorted(parents.items(), key=lambda item: item[1][0]):
        if parent in ours:
            ours.add(unique)
            found.append(pid)
    return found


def program(pid):
    buffer = ctypes.create_string_buffer(4096)
    got = libproc.proc_pidpath(pid, buffer, 4096)
    return buffer.raw[:got].decode(errors="replace") if got > 0 else ""


def boot_id():
    return subprocess.run(["sysctl", "-n", "kern.bootsessionuuid"], capture_output=True, text=True,
                          check=True).stdout.strip()


def launchctl(verb, label, *more):
    """Only these three verbs, and only for our own test jobs."""
    if verb not in ("print", "bootstrap", "bootout") or not label.startswith("smartqueue.test."):
        raise ValueError(f"launchctl must not be used for {verb} {label}")
    target = [DOMAIN, *more] if verb == "bootstrap" else [f"{DOMAIN}/{label}"]
    return subprocess.run(["launchctl", verb, *map(str, target)], capture_output=True, text=True)


def wait_until(check, limit, what, every=0.02):
    end = time.monotonic() + limit
    while True:
        value = check()
        if value:
            return value
        if time.monotonic() > end:
            raise TimeoutError(f"waited {limit} s for: {what}")
        time.sleep(every)


# What macOS may say once the creator of a process has ended.
LAUNCHD = 1


def misdirected(lines, ours, runs, strangers, since):
    """Which signals went to somebody whom they should not have gone to, and why.

    `ours` are the ids of processes that we have started. `runs` says of some
    of them which run of which job they are, as (lab, "job 1, run 1"), which is
    also how the scheduler and the supervisors give the reason for a signal.
    What only the scheduler says about who belongs to a job is no proof.

    Each line says who has created the process, as macOS says it when the signal
    goes out, and newer versions also as macOS has said it before, up to the
    supervisor. Where that begins has to be known from elsewhere.
    """
    ours, runs, wrong = {*ours, *runs}, dict(runs), []
    # A child is younger than its parent and ids only grow, so parents come first.
    for line in sorted((line for line in lines if line["sent"]), key=lambda line: line["unique"]):
        who, parent = line["unique"], line["parent"]
        # Nobody may have seen a child that did not live long, but its line
        # says who has created it.
        seen = line.get("came_from") or []
        for creator, child in [*zip(seen, [*seen[1:], who]), (parent, who)]:
            if creator in ours:
                ours.add(child)
            if creator in runs:
                runs.setdefault(child, runs[creator])
        meant = (line["lab"], line["why"])
        if who in strangers:
            why = "it must be left alone"
        elif who <= since:
            why = "it was there before we started anything"
        elif seen and parent not in (seen[-1], LAUNCHD, None):
            why = "its record contradicts itself"
        elif who not in ours:
            why = "nobody knows where it came from"
        elif line["lab"] and runs.get(who, meant) != meant:
            why = f"it belongs to {runs[who][1]} of {runs[who][0]}"
        else:
            continue
        wrong.append({"wrong_because": why, **line})
    return wrong


def output(*command):
    return subprocess.run(command, capture_output=True, text=True, cwd=HERE).stdout.strip()


def built():
    """Refuse a program that is older than its source. With `--workspace` left
    out, only `smartqueue` itself is built, and the pretended machine would go
    on with the scheduler of yesterday."""
    source = [*(HERE.parent / "src").rglob("*.rs"), HERE.parent / "Cargo.lock"]
    for name in PROGRAMS:
        own = HERE.parent / "testkit/src/bin" / f"{name}.rs"
        newest = max(file.stat().st_mtime for file in [*source, own] if file.exists())
        program = BUILD / name
        if not program.exists() or program.stat().st_mtime < newest:
            sys.exit(f"{program} is missing or older than the source: cargo build --release --workspace")


def version():
    """Which code this is, so that a reading can be told from an older one. If
    git does not say it, that must not look like code without a change."""
    commit = output("git", "rev-parse", "HEAD")
    if not commit:
        sys.exit("git does not say which code this is, so the readings would be worth nothing")
    return {"commit": commit, "changed": bool(output("git", "status", "--porcelain")),
            "program": hashlib.sha256((BUILD / "smartqueue").read_bytes()).hexdigest()}


def machine():
    return {"chip": output("/usr/sbin/sysctl", "-n", "machdep.cpu.brand_string"),
            "memory_gb": int(output("/usr/sbin/sysctl", "-n", "hw.memsize")) >> 30,
            "macos": output("/usr/bin/sw_vers", "-productVersion")}


class Series(list):
    """Readings of one kind. Printed in short, kept in full."""

    def __init__(self, values, unit="s"):
        super().__init__(round(v, 4) for v in values)
        self.unit = unit

    def __str__(self):
        if not self:
            return "none"
        return f"median {statistics.median(self):.2f} {self.unit}, longest {max(self):.2f} {self.unit} ({len(self)})"


def show(text):
    """The terminal may be gone. That must not end anything half-way."""
    try:
        print(text, flush=True)
    except OSError:
        pass


class Notes:
    """Raw readings, one JSON object per line, kept outside the repository."""

    def __init__(self, name):
        built()
        READINGS.mkdir(mode=0o700, exist_ok=True)
        stamp = time.strftime("%H%M%S")
        self.path = READINGS / f"{name}-{stamp}.jsonl"
        self.failures, self.checks = [], 0
        self("code", experiment=name, **version(), machine=machine())

    def __call__(self, kind, /, **values):
        line = {"at": round(time.time(), 4), "what": kind, **values}
        with open(self.path, "a") as out:
            out.write(json.dumps(line, default=str) + "\n")

    def check(self, passed, what, /, **values):
        self.checks += 1
        self("check", passed=bool(passed), text=what, **values)
        if not passed:
            self.failures.append(what)
            show(f"  FAILED: {what} {values}")
        return passed

    def say(self, text, /, **values):
        self("say", text=text, **values)
        show(text)


def end_in_order(number, frame):
    """Whoever asks us to end wants everything else to end as well, so what
    comes after `finally` has to run. Once is enough."""
    signal.signal(number, signal.SIG_IGN)
    sys.exit(128 + number)


class Folder:
    """The one folder that holds everything, with the guard watching it. It ends
    everything if we are gone before `clean_up`."""

    def __init__(self, notes, others=()):
        for number in (signal.SIGTERM, signal.SIGHUP):
            if signal.getsignal(number) == signal.SIG_DFL:
                signal.signal(number, end_in_order)
        self.others = list(others)
        self.path = CACHES / f"smartqueue-test-{secrets.token_hex(4)}"
        self.path.mkdir(mode=0o700)
        self.notes = notes
        self.labs = []
        (self.path / "bin").mkdir()
        for name in PROGRAMS:
            shutil.copy2(BUILD / name, self.path / "bin" / name)
        self.guard = None
        # What we have started, written down at the moment we learn of it.
        self.list = self.path / "ours.json"
        self.signals = notes.path.with_suffix(".signals")
        # Whatever was there before this very process is not ours.
        self.ours = {"boot_id": boot_id(), "since": ident(os.getpid())[0], "processes": [], "coalitions": []}
        # Whoever is on this one must never get a signal, whatever others say.
        self.strangers = {}
        for pid in self.others:
            self.leave_alone(pid)
        self.interrupted = False
        self.writing = threading.Lock()
        self.list.write_text(json.dumps(self.ours))
        notes("folder", path=str(self.path))

    def remember(self, pid, unique):
        """Put a process that we have started on the list."""
        process = {"pid": pid, "unique": unique}
        with self.writing:
            if process in self.ours["processes"]:
                return
            self.ours["processes"].append(process)
            group = coalition(pid)
            if group and group not in self.ours["coalitions"]:
                self.ours["coalitions"].append(group)
            new = self.list.with_suffix(".new")
            new.write_text(json.dumps(self.ours))
            new.replace(self.list)
            self.notes("ours", **process)

    def leave_alone(self, pid):
        """From now on a signal to this process is a failure."""
        if who := ident(pid):
            self.strangers[who[0]] = pid

    def lab(self, name, home=None, log=None):
        return self.add(Lab(self, name, home, log))

    def add(self, lab):
        self.labs.append(lab)
        return lab

    def watch(self, *options):
        # A copy outside the folder, so that the guard never counts itself. One
        # for each run: macOS ends a program whose file is written over.
        self.guard_program = READINGS / f"guard-{self.path.name[-8:]}"
        shutil.copy2(self.path / "bin/guard", self.guard_program)
        command = [self.guard_program, "--dir", self.path, "--out", self.notes.path.with_suffix(".guard.jsonl"),
                   "--list", self.list, "--until", self.path / "guard-may-end"]
        for lab in self.labs:
            command += ["--label", lab.label]
        for pid in self.others:
            command += ["--also", str(pid)]
        command += options
        # On its own, or a Ctrl-C would end it together with what it watches.
        self.guard = subprocess.Popen([str(part) for part in command], start_new_session=True)
        readings = self.notes.path.with_suffix(".guard.jsonl")
        wait_until(lambda: readings.exists() and readings.stat().st_size, 10, "the guard to watch")

    def still_allowed(self):
        if self.interrupted:
            raise Gone("interrupted")
        stopped = self.path / "ended-by-guard"
        if stopped.exists() or (self.guard and self.guard.poll() is not None):
            why = stopped.read_text() if stopped.exists() else "the guard itself has ended"
            raise Gone(f"tests were ended: {why}")

    def survivors(self):
        return [p for p in all_pids() if program(p).startswith(str(self.path))]

    def clean_up(self):
        for lab in self.labs:
            # If an experiment has failed half-way, its jobs would run on
            # without anybody who looks after them.
            try:
                lab.end_jobs()
            except Exception as error:
                # The others have to be cleaned up all the same.
                self.notes.check(False, f"{lab.name}: its jobs can be ended", error=repr(error))
            lab.unregister()
            self.notes.check(not lab.registered(), "launchd has forgotten the job", label=lab.label)
        # Only looked for. Whoever is not on our list gets no signal.
        try:
            # If the tests were ended early, a `wait` may still hope for the next scheduler.
            wait_until(lambda: not self.survivors(), 190, "all test processes to end", every=0.2)
        except TimeoutError:
            pass
        left = [(p, ident(p), program(p)) for p in self.survivors()]
        self.notes.check(not left, "no test process is left", left=left)
        if self.guard:
            ended_early = self.guard.poll() is not None
            (self.path / "guard-may-end").touch()
            self.guard.wait()
            self.guard_program.unlink()
            self.notes.check(not ended_early, "the guard watched to the end")
        # Keep what may explain a failure, then remove what we created.
        for lab in self.labs:
            lab.gather()
            kept = self.notes.path.with_suffix("") / lab.name
            for source in (lab.home / "logs", lab.path / "launchd.plist", lab.path / "daemon.log"):
                if source.is_dir():
                    shutil.copytree(source, kept / "logs", dirs_exist_ok=True)
                elif source.exists():
                    kept.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(source, kept)
        shutil.rmtree(self.path)
        self.notes.check(not self.path.exists(), "the test folder is gone")
        self.audit()

    def audit(self):
        """Go through every signal that anybody has sent, one by one."""
        # The guard has written down who came out of the programs in our folder.
        # It asks macOS who has created whom, not the scheduler.
        watched = self.notes.path.with_suffix(".guard.jsonl")
        ours = {process["unique"] for process in self.ours["processes"]}
        for line in watched.read_text().splitlines() if watched.exists() else []:
            ours.update(json.loads(line).get("ours", []))
        lines, runs, unreadable = [], {}, []
        records = [(None, file.read_text().splitlines())
                   for file in (self.signals, watched.with_suffix(".signals")) if file.exists()]
        for lab in self.labs:
            records.append((lab.name, lab.signals))
            runs.update({who: (lab.name, run) for who, run in lab.runs.items()})
            unreadable += lab.unreadable
        for name, texts in records:
            for text in texts:
                try:
                    lines.append({**json.loads(text), "lab": name})
                except (ValueError, TypeError):
                    unreadable.append(text)
        wrong = misdirected(lines, ours, runs, self.strangers, self.ours["since"])
        sent = [line for line in lines if line["sent"]]
        by_jobs = sum(line["lab"] is not None for line in sent)
        refused = collections.Counter(line["not_sent_because"] for line in lines if not line["sent"])
        self.notes("audit", sent=len(sent), by_schedulers=by_jobs, wrong=len(wrong), not_sent=refused)
        self.notes.say(f"signals: {len(sent)} sent and checked, {by_jobs} of them by schedulers and supervisors; "
                       f"{len(wrong)} to somebody else; {sum(refused.values())} not sent")
        self.notes.check(not wrong, "every signal went to a process of ours, and to the job that it was meant for",
                         wrong=wrong)
        self.notes.check(not unreadable, "every record of a signal can be read", unreadable=unreadable)

    def signal(self, who, number, why):
        """Signal one process of our list. Returns whether it was sent."""
        done = subprocess.run([self.path / "bin/signal-ours", self.list, self.signals, why,
                               str(who["pid"]), str(who["unique"]), str(int(number))],
                              capture_output=True, text=True)
        self.notes("signal", to=who, number=int(number), why=why, sent=done.returncode == 0,
                   answer=done.stdout.strip() or done.stderr.strip())
        return done.returncode == 0


class Lab:
    """One scheduler with a home and a launchd label of its own."""

    def __init__(self, folder, name, home=None, log=None):
        self.folder, self.name, self.notes = folder, name, folder.notes
        self.path = folder.path / name
        self.path.mkdir()
        self.home = home or self.path / "home"
        self.program = str(self.choose_program())
        self.fake_task = str(folder.path / "bin/fake-task")
        self.label = f"smartqueue.test.{folder.path.name[-8:]}.{name}"
        self.plist = self.path / "launchd.plist"
        self.log = log or self.path / "daemon.log"
        # Taken down by `gather`: each line about a signal, and which run each supervisor looked after.
        self.signals, self.runs, self.unreadable = {}, {}, []
        self.env = {**os.environ, "SMARTQUEUE_HOME": str(self.home)}
        self.plist.write_bytes(plistlib.dumps({
            "Label": self.label,
            "ProgramArguments": [self.program, "daemon", "--service"],
            "EnvironmentVariables": {"SMARTQUEUE_HOME": str(self.home)},
            "RunAtLoad": True,
            "KeepAlive": True,
            "ProcessType": "Interactive",
            # Only for tests, so that they never get in anyone's way.
            "Nice": 10,
            "StandardOutPath": str(self.log),
            "StandardErrorPath": str(self.log),
        }))

    def choose_program(self):
        return self.folder.path / "bin/smartqueue"

    def registered(self):
        return launchctl("print", self.label).returncode == 0

    def register(self, limit=30):
        # Nobody would remove it any more.
        if self.folder.interrupted:
            raise Gone("interrupted")
        begun = time.time()
        done = launchctl("bootstrap", self.label, self.plist)
        if done.returncode != 0:
            raise RuntimeError(f"launchd refused: {done.stderr}")
        who = self.answering(limit=limit)
        self.notes("registered", lab=self.name, daemon=who, seconds=round(time.time() - begun, 3))
        return who

    def unregister(self):
        if self.registered():
            launchctl("bootout", self.label)
            wait_until(lambda: not self.registered(), 20, "launchd to forget the job")

    def end_jobs(self):
        """Whatever has not ended yet is cancelled."""
        if not self.registered():
            return
        answer = self.ask("list")[1]
        left = [job["job"] for part in ("queued", "running") for job in answer.get(part, [])]
        for job in left:
            self.ask("cancel", job, "--force")
        for job in left:
            self.ask("wait", job, "--timeout", 20)
        if left:
            self.notes("cancelled_at_last", lab=self.name, jobs=left)

    def ask(self, *args):
        """Ask the program. Returns the exit code and its JSON answer."""
        done = subprocess.run([self.program, args[0], "--json", *map(str, args[1:])], env=self.env,
                              capture_output=True, text=True, cwd=self.path)
        try:
            return done.returncode, json.loads(done.stdout)
        except json.JSONDecodeError:
            return done.returncode, {"code": "no_answer", "message": done.stderr.strip()}

    def daemon(self):
        """Who answers, as {"pid", "unique"}, or None."""
        code, answer = self.ask("machine")
        if code != 0 or not answer.get("unique"):
            return None
        self.folder.remember(answer["process"], answer["unique"])
        return {"pid": answer["process"], "unique": answer["unique"]}

    def answering(self, other_than=None, limit=30):
        def check():
            who = self.daemon()
            return who if who and who != other_than else None
        return wait_until(check, limit, "the scheduler to answer")

    def try_submit(self, *command, mb=100, can_stop=True, gpu=False, options=()):
        """Exit code and answer."""
        return self.ask("submit", "--mem", f"{mb} MB", "--can-stop", "yes" if can_stop else "no",
                        "--gpu", "yes" if gpu else "no", *options, "--", *command)

    def submit(self, *command, env=(), options=(), **facts):
        extra = [part for pair in env for part in ("--env", pair)]
        code, job = self.try_submit(*command, options=[*options, *extra], **facts)
        if code != 0:
            raise RuntimeError(f"not accepted: {job}")
        return job["job"]

    def status(self, job):
        return self.ask("status", job)[1]

    def wait_for(self, job, *states, limit=30):
        def check():
            answer = self.status(job)
            return answer if answer.get("state") in states else None
        return wait_until(check, limit, f"job {job} to be {' or '.join(states)}")

    def gather(self):
        """Take down who was signalled and who looked after which job. Has to be
        called before anything of that is deleted, and may be called often."""
        for file in sorted(self.home.glob("logs/signals*.jsonl")):
            try:
                self.signals.update(dict.fromkeys(file.read_text().splitlines()))
            except (OSError, ValueError) as error:
                self.unreadable.append(repr(error))
        for paper in self.home.glob("jobs/*/attempt-*.start.json"):
            run = paper.name.split(".")[0].split("-")[1]
            # Some experiments fill it with nonsense. Then the guard has to know.
            try:
                self.runs[sealed(paper)["supervisor"]["unique"]] = f"job {paper.parent.name}, run {run}"
            except (OSError, ValueError, KeyError, TypeError):
                pass

    def job_file(self, job, name):
        return self.home / "jobs" / str(job) / name

    def supervisor(self, job, run):
        """Started by our scheduler, which wrote down who it is."""
        paper = sealed(self.job_file(job, f"attempt-{run}.start.json"))
        self.folder.remember(**paper["supervisor"])
        return paper["supervisor"]


class SmallMachine(Lab):
    """The same on a machine that does not exist, with 4 GB of memory. Sizes in
    the experiments are a sixteenth of what they would be with 64 GB.

    Our own jobs are measured as they are. What other programs use, how short
    macOS says that memory is, and even a restart of the machine are only
    claimed, in a file that can be changed at any time.
    """

    def __init__(self, folder, name, config="", **machine):
        self.machine = {"total_mb": 4096, "outside_mb": 640, "gpu_limit_mb": 3328, **machine}
        super().__init__(folder, name)
        self.home.mkdir(mode=0o700)
        (self.home / "config.toml").write_text(f"disk_min = 1\n{config}\n")

    def choose_program(self):
        program = self.path / "smartqueue"
        shutil.copy2(self.folder.path / "bin/pretend", program)
        self.claim()
        return program

    def claim(self, **changes):
        """Change what the machine is said to be like."""
        self.machine.update(changes)
        new = self.path / "machine.new"
        new.write_text(json.dumps(self.machine))
        new.replace(self.path / "machine.json")
        self.notes("machine", lab=self.name, **self.machine)

    def configure(self, config):
        (self.home / "config.toml").write_text(f"disk_min = 1\n{config}\n")
        code, answer = self.ask("reload")
        if code != 0:
            raise RuntimeError(f"these settings are refused: {answer}")


def finish(notes, name):
    notes.check(notes.checks, "anything has been checked at all")
    failed = len(notes.failures)
    notes("end", failures=notes.failures)
    show(f"{name}: {'PASSED' if not failed else f'{failed} CHECKS FAILED'}   readings: {notes.path.name}")
    return 1 if failed else 0
