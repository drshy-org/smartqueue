"""Stop a job half way and let it run again: is everything as before?"""

import json
import sys
import time

import lab


def main():
    notes = lab.Notes("exp2")
    folder = lab.Folder(notes, others=map(int, [a for a in sys.argv[1:] if a != "--also"]))
    try:
        one = folder.lab("one")
        folder.watch()
        one.register()
        work = folder.path / "a folder with spaces"
        work.mkdir()
        odd = ["PLAIN=1", "SPACES=a b  c", "QUOTES=\"'`$HOME\\", "EMPTY=", "UNICODE=\u00e9\u4e2d", "LINES=a\tb",
               "PYTHONPATH=/nowhere", "DYLD_FALLBACK_LIBRARY_PATH=/nowhere"]
        for name, command in {
            "fake task": [one.fake_task, "--show", "--seconds", "60"],
            "python": ["/usr/bin/python3", "-uc", "import os, time; print('folder:', os.getcwd());"
                       "[print('env:', k, '=', v) for k, v in sorted(os.environ.items())]; time.sleep(60)"],
            "sh": ["/bin/sh", "-c", "echo folder: $PWD; env | sort; sleep 60"],
        }.items():
            env = [part for pair in odd for part in ("--env", pair)]
            code, job = one.ask("submit", "--mem", "0.1", "--can-stop", "yes", "--gpu", "no",
                                "--cwd", work, *env, "--", *command)
            notes.check(code == 0, "accepted", answer=job)
            job = job["job"]
            logs, supervisors = [], []
            for run in (1, 2):
                log = one.job_file(job, f"attempt-{run}.log")
                lab.wait_until(lambda: log.exists() and "UNICODE" in log.read_text(), 20, f"run {run}")
                time.sleep(0.5)
                supervisors.append(one.supervisor(job, run))
                if run == 1:
                    one.ask("test-stop", job)
                logs.append(log)
            text = [log.read_text() for log in logs]
            marker = [json.loads(json.dumps(line)) for t in text for line in t.splitlines()
                      if "SMARTQUEUE_JOB" in line]
            same = [[line for line in t.splitlines() if "SMARTQUEUE_JOB" not in line] for t in text]
            # The environment may hold secrets: keep names, not values.
            names = [[line.split("=", 1)[0] for line in t] for t in same]
            notes("logs", command=name, first=names[0], second=names[1])
            notes.check(same[0] == same[1], f"{name}: folder and environment are the same")
            notes.check(str(work) in text[0], f"{name}: it ran in the folder it was submitted with")
            notes.check(all("a b  c" in t and "\u4e2d" in t for t in text), f"{name}: odd values arrive unchanged")
            notes.check(len(marker) == 2 and marker[0].endswith(f":{job}:1") and marker[1].endswith(f":{job}:2"),
                        f"{name}: only the marker differs, by the number of the run")
            notes.check(supervisors[0] != supervisors[1], f"{name}: the second run has a supervisor of its own")
            answer = one.status(job)
            notes.check(answer["job"] == job and answer["attempt"] == 2, f"{name}: same job, second run")
            notes.say(f"{name}: {len(same[0])} lines, the same both times: {same[0] == same[1]}; both logs exist")
            one.ask("cancel", job)
            one.wait_for(job, "cancelled")
            notes.check([log.read_text() for log in logs] == text or name == "fake task",
                        f"{name}: both logs are still there afterwards")
    finally:
        folder.clean_up()
    return lab.finish(notes, "experiment 2")


if __name__ == "__main__":
    sys.exit(main())
