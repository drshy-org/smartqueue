"""Does a program that asks over MCP hear the same as somebody at the command line?

    agents.py [--also PID...]

Jobs are brought into each of the nine states on a pretended machine. In each of
them all tools that only look are asked that way, and the same with `--json` on
the command line. Then what the interface has to do besides: turns, waiting,
giving up a wait, mistakes, and sessions that are closed while they wait and
come back.
"""

import json
import subprocess
import sys
import threading
import time

import lab

# These go on while somebody asks.
MOVING = {"updated_at", "waited_secs", "ran_secs", "silent_secs", "used_gb", "available_gb", "disk_free_gb",
          "clients_waiting", "pages_back", "peak_gb", "short_by_gb", "last_lines", "load"}


class Agent:
    """One session of a program such as an agent: `mcp` is asked over its standard input."""

    def __init__(self, one, name="tester", env=None):
        self.process = subprocess.Popen([one.program, "mcp"], env={**one.env, **(env or {})}, cwd=one.path, text=True,
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        one.folder.remember(self.process.pid, lab.ident(self.process.pid)[0])
        self.count, self.answers = 0, {}
        self.changed = threading.Condition()
        threading.Thread(target=self.listen, daemon=True).start()
        self.hello = self.ask("initialize", protocolVersion="2025-06-18", capabilities={},
                              clientInfo={"name": name, "version": "1"})["result"]
        self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def listen(self):
        for line in self.process.stdout:
            answer = json.loads(line)
            with self.changed:
                self.answers[answer["id"]] = answer
                self.changed.notify_all()

    def send(self, message):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def begin(self, method, **params):
        self.count += 1
        self.send({"jsonrpc": "2.0", "id": self.count, "method": method, "params": params})
        return self.count

    def answer(self, number, limit=30):
        with self.changed:
            if not self.changed.wait_for(lambda: number in self.answers, limit):
                raise TimeoutError(f"no answer to request {number}")
            return self.answers.pop(number)

    def ask(self, method, **params):
        return self.answer(self.begin(method, **params))

    def call(self, tool, limit=30, **arguments):
        """Whether it worked, and what the tool says."""
        result = self.answer(self.begin("tools/call", name=tool, arguments=arguments), limit)["result"]
        return not result["isError"], json.loads(result["content"][0]["text"])

    def end(self):
        self.process.stdin.close()
        return self.process.wait(10)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        """Also if something has failed, nothing of it stays."""
        if self.process.poll() is None:
            self.end()


def still(value):
    """Without what changes from one moment to the next."""
    if isinstance(value, dict):
        return {k: still(v) for k, v in value.items() if k not in MOVING}
    return [still(v) for v in value] if isinstance(value, list) else value


def compare(one, agent, notes, state, job):
    """All that can be asked about a job, both ways."""
    pairs = {"status": (("status", job), {"job": job}), "logs": (("logs", job), {"job": job}),
             "list": (("list",), {}), "machine": (("machine",), {}),
             "wait": (("wait", job, "--timeout", 0), {"job": job, "timeout_secs": 0})}
    same = 0
    for tool, (words, arguments) in pairs.items():
        for _ in range(3):
            here = one.ask(*words)[1]
            fine, there = agent.call(tool, **arguments)
            # Something may have happened in between. Not three times in a row.
            if still(here) == still(there) and here.keys() == there.keys():
                break
        ok = fine and still(here) == still(there) and here.keys() == there.keys()
        if tool in ("status", "wait"):
            ok = ok and there["state"] == state
        notes.check(ok, f"{state}: `{tool}` says the same both ways", here=here, there=there)
        same += ok
    return same


def nine_states(one, agent, notes, results):
    sh = lambda text: ["/bin/sh", "-c", text]
    long = {"command": ["/bin/sleep", "300"], "cwd": str(one.path), "need_gb": 0.1, "can_stop": True, "uses_gpu": False}
    counts = {}

    def submit(**changes):
        fine, answer = agent.call("submit", **{**long, **changes})
        notes.check(fine, "the agent's job is accepted", answer=answer)
        return answer["job"]

    def look(state, job):
        lab.wait_until(lambda: one.status(job)["state"] == state, 60, state, every=0.1)
        counts[state] = compare(one, agent, notes, state, job)

    done = submit(command=["/usr/bin/true"])
    look("succeeded", done)
    look("failed", submit(command=sh("echo sorry; exit 3")))
    running = submit()
    look("running", running)
    look("queued", submit(need_gb=3.2))
    waiting = one.ask("list")[1]["queued"][0]["job"]
    agent.call("cancel", job=waiting)
    look("cancelled", waiting)
    stubborn = submit(command=[str(one.fake_task), "--ignore-term", "--seconds", "300"])
    one.wait_for(stubborn, "running")
    time.sleep(1)  # From then on it takes no notice.
    agent.call("cancel", job=stubborn)
    look("stopping", stubborn)
    one.wait_for(stubborn, "cancelled")
    # Everything of it is ended, and it may not run again.
    broken = submit(can_stop=False)
    one.wait_for(broken, "running")
    supervisor = one.supervisor(broken, 1)
    family = [(p, lab.ident(p)[0]) for p in lab.family(supervisor["unique"])]
    for pid, unique in [(supervisor["pid"], supervisor["unique"]), *family]:
        one.folder.remember(pid, unique)
        one.folder.signal({"pid": pid, "unique": unique}, 9, "all of a job that may not run again")
    look("interrupted", broken)
    greedy = submit(command=[str(one.fake_task), "--mb", "300", "--cap-mb", "310", "--seconds", "300"], stop_above_gb=0.2)
    look("gave_up", greedy)
    # Others take the memory that it has given back.
    one.claim(outside_mb=3400)
    one.ask("test-stop", running)
    look("requeued", running)
    one.claim(outside_mb=640)
    agent.call("cancel", job=running)
    results["states"] = counts
    notes.say(f"{len(counts)} states, {sum(counts.values())} of {5 * len(counts)} answers the same both ways")
    notes.check(len(counts) == 9, "all nine states have been seen", states=list(counts))


def manners(one, agent, notes, results):
    check = notes.check
    check(agent.hello["protocolVersion"] == "2025-06-18" and agent.hello["capabilities"] == {"tools": {}},
          "they agree on a version", hello=agent.hello)
    tools = {t["name"]: t for t in agent.ask("tools/list")["result"]["tools"]}
    check(sorted(tools) == sorted(["submit", "status", "list", "wait", "cancel", "retry", "logs", "machine"]),
          "there are eight tools", tools=list(tools))
    results["characters for the list of tools"] = len(json.dumps(list(tools.values())))
    usual = {"command": ["/bin/sleep", "2"], "cwd": str(one.path), "need_gb": 0.1, "can_stop": True, "uses_gpu": False}

    # Twice the same request is one job, whoever sends it.
    first = agent.call("submit", **usual, request_id="twice")[1]
    again = agent.call("submit", **usual, request_id="twice")[1]
    check(first["job"] == again["job"], "the same request id twice is one job", first=first, again=again)
    check(first["submitted_by"].startswith("tester "), "the session has a name", by=first["submitted_by"])
    other = Agent(one, "tester")
    theirs = other.call("submit", **usual)[1]
    check(theirs["submitted_by"] != first["submitted_by"], "another session is somebody else")

    # A wait does not hold up anything else, and nobody has to wait to its end.
    slow = agent.call("submit", **{**usual, "command": ["/bin/sleep", "60"]})[1]["job"]
    waiting = agent.begin("tools/call", name="wait", arguments={"job": slow, "timeout_secs": 100})
    begun = time.time()
    check(agent.call("machine")[0] and time.time() - begun < 2, "others are answered meanwhile")
    agent.send({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": waiting}})
    lab.wait_until(lambda: one.ask("machine")[1]["clients_waiting"] == 0, 15, "the wait to be given up", every=0.2)
    check(waiting not in agent.answers, "who has given up gets no answer")
    begun = time.time()
    fine, answer = agent.call("wait", job=slow, timeout_secs=7)
    took = time.time() - begun
    check(fine and not answer["finished"] and 6.9 < took < 8, "a wait ends in time", seconds=took, answer=answer)
    fine, answer = agent.call("wait", job=theirs["job"], timeout_secs=20)
    check(answer["state"] == "succeeded", "a wait ends with the job", answer=answer)

    # Mistakes.
    without = {k: v for k, v in usual.items() if k != "can_stop"}
    for what, tool, arguments, code in [
        ("a missing answer", "submit", without, "missing_field"),
        ("an unknown word", "submit", {**usual, "memory": 3}, "bad_value"),
        ("a relative folder", "submit", {**usual, "cwd": "here"}, "bad_value"),
        ("a command in one piece", "submit", {**usual, "command": "sleep 1"}, "bad_value"),
        ("no memory", "submit", {**usual, "need_gb": 0}, "bad_value"),
        ("too much memory", "submit", {**usual, "need_gb": 900}, "too_large"),
        ("an unknown job", "status", {"job": 999}, "not_found"),
        ("a job that has succeeded", "retry", {"job": theirs["job"]}, "already_succeeded"),
        ("an unknown run", "logs", {"job": theirs["job"], "attempt": 7}, "bad_value"),
    ]:
        fine, answer = agent.call(tool, **arguments)
        check(not fine and answer.get("code") == code and answer.get("advice"), f"{what} is explained", answer=answer)
    check(agent.ask("tools/call", name="format_disk")["error"]["code"] == -32602, "an unknown tool")
    check(agent.ask("resources/list")["error"]["code"] == -32601, "an unknown method")
    agent.process.stdin.write("{nonsense\n")
    agent.process.stdin.flush()
    check(agent.answer(None)["error"]["code"] == -32700, "nonsense is refused, and it goes on")
    check(agent.ask("ping")["result"] == {}, "it is still there")
    inside = Agent(one, env={"SMARTQUEUE_JOB": "x:1:1"})
    fine, answer = inside.call("wait", job=slow)
    check(not fine and answer["code"] == "nested_wait", "no job waits for another", answer=answer)
    check(inside.end() == 0 and other.end() == 0, "it ends with whoever has started it")
    check(one.status(slow)["state"] == "running", "the jobs of an agent do not end with it")
    agent.call("cancel", job=slow)
    one.unregister()
    fine, answer = agent.call("status", job=slow)
    check(not fine and answer["code"] == "daemon_down", "a scheduler that is gone is said to be gone", answer=answer)
    one.register()
    check(agent.call("status", job=slow)[0], "and the session goes on once it is back")


def comes_back(one, agent, notes, results):
    """A session is closed while it waits. The next one hears what the first would have heard."""
    results["seconds until a wait is forgotten"] = forgotten = {}
    for how in ("its input ends", "it is ended by force"):
        def check(passed, what, how=how, **values):
            return notes.check(passed, f"{how}: {what}", **values)

        marks = one.path / f"marks {how}"
        script = 'echo "$SMARTQUEUE_JOB" >> "$0"; sleep 12; echo precious; exit 5'
        request = {"command": ["/bin/sh", "-c", script, str(marks)], "cwd": str(one.path), "need_gb": 0.1,
                   "can_stop": True, "uses_gpu": False, "request_id": f"comes back, {how}"}
        with Agent(one, "first") as first:
            job = first.call("submit", **request)[1]["job"]
            # Somebody has just run out of memory, and after that it waits for calm.
            one.wait_for(job, "running", limit=60)
            first.begin("tools/call", name="wait", arguments={"job": job, "timeout_secs": 100})
            lab.wait_until(lambda: one.ask("machine")[1]["clients_waiting"] == 1, 5, "it to wait")
            if how == "its input ends":
                check(first.end() == 0, "it ends, although it is still waiting for an answer")
            else:
                who = {"pid": first.process.pid, "unique": lab.ident(first.process.pid)[0]}
                check(one.folder.signal(who, 9, "end a session of an agent"), "it is gone")
                first.process.wait(10)
        begun = time.time()
        lab.wait_until(lambda: one.ask("machine")[1]["clients_waiting"] == 0, 9, "the wait to be forgotten")
        forgotten[how] = round(time.time() - begun, 2)
        check(one.status(job)["state"] == "running", "the job does not care", answer=one.status(job))

        # Its variables differ, as those of a new session do.
        with Agent(one, "second", env={"SESSION": "another"}) as second:
            waiting = second.begin("tools/call", name="wait", arguments={"job": job, "timeout_secs": 50})
            fine, answer = second.call("submit", **request)
            check(fine and (answer["job"], answer["state"], answer["attempt"]) == (job, "running", 1),
                  "the same request leads to the job that runs", answer=answer)
            result = json.loads(second.answer(waiting, 60)["result"]["content"][0]["text"])
            check((result["job"], result["state"], result["exit_code"], result["attempt"], result["last_lines"]) ==
                  (job, "failed", 5, 1, ["precious"]), "who waits for the number gets the result", answer=result)
            fine, answer = second.call("submit", **request)
            check(fine and (answer["job"], answer["state"]) == (job, "failed"), "the request still leads to it",
                  answer=answer)
            fine, again = second.call("wait", job=answer["job"])
            check(fine and again == result, "who has sent the request again gets the same result", first=result,
                  again=again)
        time.sleep(2)
        check(len(marks.read_text().splitlines()) == 1 and one.status(job)["attempt"] == 1, "it has run once",
              marks=marks.read_text())


def hangs_up(one, agent, notes, results):
    """Sessions that are closed before they hear the number. Whether the first request
    has arrived or not, with the second one the job runs, and only once."""
    arrived = 0
    for turn in range(10):
        marks = one.path / f"marks-{turn}"
        request = {"command": ["/bin/sh", "-c", 'echo x >> "$0"', str(marks)], "cwd": str(one.path), "need_gb": 0.01,
                   "can_stop": True, "uses_gpu": False, "request_id": f"hangs up {turn}"}
        answer = one.ask("list", "--limit", 100)[1]
        last = max(j["job"] for part in ("running", "queued", "finished") for j in answer[part])
        with Agent(one, "first") as first:
            first.begin("tools/call", name="submit", arguments=request)
            time.sleep(turn * 0.001)
        with Agent(one, "second") as second:
            fine, answer = second.call("submit", **request)
            notes.check(fine and answer["job"] == last + 1, "both requests are one job", answer=answer, before=last)
            arrived += answer.get("submitted_by", "").startswith("first ")
            fine, answer = second.call("wait", job=answer["job"])
            notes.check(fine and answer["state"] == "succeeded" and marks.read_text() == "x\n", "it has run once",
                        answer=answer, marks=marks.read_text() if marks.exists() else None)
    results["of 10 requests without an answer had arrived"] = arrived


def main():
    args = sys.argv[1:]
    notes = lab.Notes("agents")
    folder = lab.Folder(notes, others=map(int, args[1:] if args[:1] == ["--also"] else args))
    results = {}
    try:
        one = folder.add(lab.SmallMachine(folder, "one"))
        folder.watch()
        one.register()
        agent = Agent(one)
        for part in (nine_states, manners, comes_back, hangs_up):
            try:
                part(one, agent, notes, results)
            except (TimeoutError, RuntimeError, KeyError, IndexError) as error:
                notes.check(False, f"{part.__name__}: came to its end: {error!r}", list=one.ask("list")[1])
        agent.end()
        for part in ("running", "queued"):
            for job in one.ask("list")[1].get(part, []):
                one.ask("cancel", job["job"])
                one.ask("wait", job["job"], "--timeout", 30)
    finally:
        folder.clean_up()
    notes("results", **results)
    return lab.finish(notes, "agents")


if __name__ == "__main__":
    sys.exit(main())
