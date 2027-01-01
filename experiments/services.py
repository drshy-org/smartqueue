"""Services that work for a job are not a part of it.

A job talks to something that runs all the time, and that starts a process on
its behalf: a terminal multiplexer, a container engine, a browser, an editor, a
database, a compile cache, `open`. Or the job is the first to need such a
service and brings it up. In none of these cases may a stop touch the service
or what it has started, and in none may a second copy of the job run while
something of the first one may still be there.

Everything here is our own: a `screen` with a folder of its own, an app without
windows that is made for this test, and a small service that stands for all
those that are not installed.
"""

import json
import os
import plistlib
import shutil
import signal
import subprocess
import sys
import time

import lab
from strangers import PYTHON, STRANGER

SCREEN = "/usr/bin/screen"
LSREGISTER = ("/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework"
              "/Support/lsregister")

# Starts a worker for whoever asks, with the environment of the one who asks,
# as many real services do. Writes down every signal.
SERVICE = r"""
import json, os, signal, socket, subprocess, sys
path, log, worker_log, leave, stranger = sys.argv[1:]
out = open(log, "a", buffering=1)
for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP, signal.SIGUSR1):
    signal.signal(number, lambda n, frame: out.write(f"received {n}\n"))
s = socket.socket(socket.AF_UNIX); s.bind(path); s.listen(); s.settimeout(0.2)
out.write("ready\n")
workers = []
told = [leave, os.path.join(os.path.dirname(leave), "ended-by-guard")]
while os.path.isdir(os.path.dirname(leave)) and not any(map(os.path.exists, told)):
    try: c, _ = s.accept()
    except socket.timeout: continue
    c.settimeout(5)
    env = json.loads(c.makefile().readline())
    workers.append(subprocess.Popen([sys.executable, "-c", stranger, worker_log, "1", leave], env=env,
                                    start_new_session=True))
    c.sendall(b"%d\n" % workers[-1].pid); c.close()
for worker in workers: worker.wait()
out.write("left by itself\n")
"""

# The job. `helper` says how long the one lives that brings the service up.
CLIENT = r"""
import json, os, socket, subprocess, sys, time
helper, path, service = float(sys.argv[1]), sys.argv[2], sys.argv[3:]
def connect():
    s = socket.socket(socket.AF_UNIX); s.connect(path); return s
try: s = connect()
except OSError:
    if os.fork() == 0:
        time.sleep(helper)
        subprocess.Popen(service, start_new_session=True)
        time.sleep(helper); os._exit(0)
    os.wait()
    for _ in range(200):
        try: s = connect(); break
        except OSError: time.sleep(0.05)
s.sendall(json.dumps(dict(os.environ)).encode() + b"\n"); print("worker", s.recv(20).decode(), flush=True)
time.sleep(120)
"""


class Outsider:
    """Somebody who writes down signals, and leaves when told to."""

    def __init__(self, folder, name):
        self.log, self.leave = folder.path / f"{name}.log", folder.path / f"{name}.leave"
        self.who = None

    def command(self):
        return [PYTHON, "-c", STRANGER, str(self.log), "1", str(self.leave)]

    def ready(self):
        lab.wait_until(lambda: self.log.exists() and "ready" in self.log.read_text(), 30, f"{self.log.name}")
        found = [p for p in lab.all_pids() if str(self.log) in arguments(p)]
        # Whoever started it may have the same words in its command line.
        self.pid = max(found, key=lambda p: lab.ident(p)[0])
        self.who = lab.ident(self.pid)[0]
        return self

    def untouched(self):
        now = lab.ident(self.pid)
        return bool(now) and now[0] == self.who and "received" not in self.log.read_text()

    def end(self):
        self.leave.touch()
        lab.wait_until(lambda: (now := lab.ident(self.pid)) is None or now[0] != self.who, 15, "it to leave")
        return self.log.read_text().rstrip().endswith("left by itself")


class Untold:
    """It cannot write down signals. So it only counts whether it lives."""

    def __init__(self, pid, who):
        self.pid, self.who = pid, who

    def untouched(self):
        return lab.ident(self.pid) == self.who

    def end(self):
        lab.wait_until(lambda: lab.ident(self.pid) is None, 40, "it to end")
        return True


def arguments(pid):
    return subprocess.run(["/bin/ps", "-wwo", "command=", "-p", str(pid)], capture_output=True, text=True).stdout \
        if lab.program(pid) == PYTHON_PROGRAM else ""


PYTHON_PROGRAM = subprocess.run([PYTHON, "-c", "import ctypes,os; b=ctypes.create_string_buffer(4096); "
                                 "ctypes.CDLL('/usr/lib/libproc.dylib').proc_pidpath(os.getpid(), b, 4096); "
                                 "print(b.value.decode())"], capture_output=True, text=True).stdout.strip()


ALL, RERUN, NOTHING = "the job waits", "only a second run waits", "nothing waits"


def stop_everything(folder, one, notes, name, job, others, named=(), waits=NOTHING, quiet=()):
    """Stop a job in every way there is.

    `others` must not be touched. `named` are those that the status has to
    list, which was found out without asking the scheduler. There is one
    warning for each, except for `quiet`, whose creator is on the list too.
    """
    want = {o.pid for o in named}
    for other in others:
        folder.leave_alone(other.pid)

    def listed():
        return {entry["pid"]: entry["why"] for entry in one.status(job).get("left_alone", [])}

    if want:
        lab.wait_until(lambda: want <= set(listed()), 20, "all of them to be noticed")
    time.sleep(1.5)
    left = listed()
    notes("left_alone", name=name, left=left)
    notes.check(set(left) == want and all(left.values()), f"{name}: the status names exactly those, and why",
                left=left, want=want)
    said = (one.home / "logs/scheduler.log").read_text().splitlines()
    warned = [line for line in said if f"warning: job {job}: process " in line]
    loud = want - {o.pid for o in quiet}
    notes.check(len(warned) == len(loud) and all(any(f"process {pid} " in line for line in warned) for pid in loud),
                f"{name}: one warning for each", warned=warned)
    supervisor = one.supervisor(job, 1)
    one.ask("test-stop", job)
    if waits != NOTHING:
        lab.wait_until(lambda: lab.ident(supervisor["pid"]) is None, 20, "the supervisor to end")
        time.sleep(2.5)
        state = one.status(job)
        notes.check(state["attempt"] == 1, f"{name}: no second copy meanwhile", state=state)
        answer = one.ask("test-rerun", job)[1]
        time.sleep(1.5)
        # Once only leftovers are in the way, the job waits for them anyway.
        waits_already = waits == RERUN and answer.get("state") == "requeued"
        notes.check((answer.get("code") == "still_running" or waits_already) and one.status(job)["attempt"] == 1,
                    f"{name}: nor on demand", answer=answer)
    else:
        lab.wait_until(lambda: (s := one.status(job))["attempt"] == 2 and s["state"] == "running", 20, "run 2")
        # Whoever did not come out of the job does not keep it waiting. Once
        # more, but this time the scheduler has to do it alone.
        folder.signal(one.supervisor(job, 2), signal.SIGKILL, "supervisor of a job that uses a service")
        time.sleep(0.5)
    one.ask("cancel", job)
    if waits == ALL:
        time.sleep(1.5)
        notes.check(one.status(job)["state"] == "stopping", f"{name}: the job waits for them")
    else:
        one.wait_for(job, "cancelled", limit=15)
    time.sleep(1)
    fine = all(o.untouched() for o in others)
    notes.check(fine, f"{name}: nobody else was touched")
    notes.say(f"{name}: {len(want)} named, {waits}; untouched: {fine}")
    for other in others:
        notes.check(other.end(), f"{name}: it lived until it left by itself")
    if waits == ALL:
        one.wait_for(job, "cancelled", limit=15)


def fake_service(folder, one, notes, name, already_running, helper=0.0):
    """Stands for containers, browsers, editors, databases, compile caches."""
    service, worker = Outsider(folder, f"{name}-service"), Outsider(folder, f"{name}-worker")
    service.leave = worker.leave
    path = folder.path / f"{name[:4]}.sock"
    command = [PYTHON, "-c", SERVICE, str(path), str(service.log), str(worker.log), str(worker.leave), STRANGER]
    outside = None
    try:
        if already_running:
            outside = subprocess.Popen(command, start_new_session=True)
            service.ready()
        job = one.submit(PYTHON, "-c", CLIENT, helper, path, *command)
        service.ready(), worker.ready()
        both = [service, worker]
        if already_running:
            stop_everything(folder, one, notes, f"service, {name}", job, both)
        else:
            stop_everything(folder, one, notes, f"service, {name}", job, both, both, ALL, quiet=[worker])
    finally:
        worker.leave.touch()
        if outside:
            outside.wait(15)


def shared_service(folder, one, notes):
    """One job brings the service up, and it stays. Another job uses it. Both
    are in the same group, so only the order in time tells them apart."""
    service, worker = Outsider(folder, "shared-service"), Outsider(folder, "shared-worker")
    service.leave = worker.leave
    path = folder.path / "shared.sock"
    command = [PYTHON, "-c", SERVICE, str(path), str(service.log), str(worker.log), str(worker.leave), STRANGER]
    try:
        first = one.submit("/bin/sh", "-c", '("$@" &) ; sleep 2', "x", *command)
        service.ready()
        job = one.submit(PYTHON, "-c", CLIENT, 0, path, *command)
        worker.ready()
        stop_everything(folder, one, notes, "service of another job", job, [service, worker])
        one.wait_for(first, "succeeded", limit=30)
    finally:
        worker.leave.touch()


def screen(folder, one, notes, kind):
    """The real `screen`, with a folder of its own for its sockets."""
    sockets = folder.path / f"s-{kind[:3]}"
    sockets.mkdir(mode=0o700)
    window, first = Outsider(folder, f"screen-{kind}"), Outsider(folder, f"screen-{kind}-first")
    env = {**os.environ, "SCREENDIR": str(sockets)}
    program = window.command()
    if kind == "hidden":
        # Only programs of macOS, whose environment nobody can read.
        program = ["/bin/sh", "-c", 'while [ -d "$3" ] && [ ! -e "$1" ] && [ ! -e "$2" ]; do sleep 0.3; done', "x",
                   str(window.leave), str(folder.path / "ended-by-guard"), str(folder.path)]
    try:
        if kind == "running":
            subprocess.run([SCREEN, "-dmS", "sqtest", *first.command()], env=env, check=True)
            first.ready()
            action = f'"{SCREEN}" -S sqtest -X screen "$@"'
        elif kind == "proven":
            action = f'"{SCREEN}" -D -m -S sqtest "$@" &'
        else:
            action = f'"{SCREEN}" -dmS sqtest "$@"'
        job = one.submit("/bin/sh", "-c", f"{action}\nsleep 120", "x", *program, env=[f"SCREENDIR={sockets}"])
        if kind == "hidden":
            def servers():
                return [p for p in lab.all_pids() if lab.program(p) == SCREEN and str(window.leave) in words(p)]

            # The one that was started leaves, and one that it has started stays.
            lab.wait_until(servers, 20, "`screen`")
            time.sleep(1)
            [server], chain = servers(), []
        else:
            window.ready()
            # The program in the window was started by `login`, and that by
            # `screen` itself.
            parents, chain, server = {}, [], window.pid
            for line in subprocess.run(["/bin/ps", "-axo", "pid=,ppid="], capture_output=True, text=True).stdout.splitlines():
                pid, parent = map(int, line.split())
                parents[pid] = parent
            while parents.get(server, 1) != 1 and lab.program(server) != SCREEN:
                server = parents[server]
                chain.append(server)
        notes.check(lab.program(server) == SCREEN, "the process of `screen` is known", chain=chain)
        server = Untold(server, lab.ident(server))
        between = [Untold(pid, lab.ident(pid)) for pid in chain[:-1]]
        name = f"screen, {kind}"
        if kind == "running":
            stop_everything(folder, one, notes, name, job, [window, first, server])
        elif kind == "new":
            stop_everything(folder, one, notes, name, job, [window, server], [window, server], ALL)
        elif kind == "hidden":
            server.end = lambda once=server.end: window.leave.touch() or once()
            stop_everything(folder, one, notes, name, job, [server], [server], RERUN)
        else:
            everyone = [window, server, *between]
            stop_everything(folder, one, notes, name, job, everyone, everyone, ALL, quiet=[window, *between])
    finally:
        for one_of_them in (window, first):
            one_of_them.leave.touch()


def words(pid):
    return subprocess.run(["/bin/ps", "-wwo", "command=", "-p", str(pid)], capture_output=True, text=True).stdout


def opened(folder, one, notes):
    """The real `open`, with an app that has no windows and no icon."""
    app = folder.path / "SmartqueueTest.app"
    (app / "Contents/MacOS").mkdir(parents=True)
    shutil.copy2(folder.path / "bin/fake-task", app / "Contents/MacOS/task")
    (app / "Contents/Info.plist").write_bytes(plistlib.dumps({
        "CFBundleIdentifier": f"smartqueue.test.{folder.path.name[-8:]}.background", "CFBundleExecutable": "task",
        "CFBundlePackageType": "APPL", "CFBundleName": "SmartqueueTest", "LSBackgroundOnly": True}))
    program = str((app / "Contents/MacOS/task").resolve())
    try:
        job = one.submit("/bin/sh", "-c", 'open -g -n "$1" --args --seconds 25; sleep 120', "x", app)
        pid = lab.wait_until(lambda: next((p for p in lab.all_pids() if lab.program(p) == program), None), 15, "the app")
        notes("opened", pid=pid, marker="SMARTQUEUE_JOB=" in subprocess.run(
            ["/bin/ps", "-Ewwo", "command=", "-p", str(pid)], capture_output=True, text=True).stdout,
              group=lab.coalition(pid), group_of_scheduler=lab.coalition(one.daemon()["pid"]))
        stop_everything(folder, one, notes, "app, opened by a job", job, [Untold(pid, lab.ident(pid))])
    finally:
        subprocess.run([LSREGISTER, "-u", str(app)], capture_output=True)


def main():
    notes = lab.Notes("services")
    args = sys.argv[1:]
    folder = lab.Folder(notes, others=map(int, args[1:] if args[:1] == ["--also"] else args))
    try:
        one = folder.lab("one")
        folder.watch()
        one.register()
        for case in (lambda: fake_service(folder, one, notes, "already running", True),
                     lambda: fake_service(folder, one, notes, "first needed by the job", False, helper=1.3),
                     lambda: fake_service(folder, one, notes, "quickly brought up", False),
                     lambda: shared_service(folder, one, notes),
                     *(lambda kind=kind: screen(folder, one, notes, kind) for kind in ("running", "new", "hidden", "proven")),
                     lambda: opened(folder, one, notes)):
            folder.still_allowed()
            case()
        lines = [json.loads(line) for line in (one.home / "logs/signals.jsonl").read_text().splitlines()]
        names = sorted({line["name"] for line in lines if line["sent"]})
        notes.say(f"the scheduler sent {sum(line['sent'] for line in lines)} signals, to {names}")
        notes("signals", lines=lines)
    finally:
        folder.clean_up()
    return lab.finish(notes, "services")


if __name__ == "__main__":
    sys.exit(main())
