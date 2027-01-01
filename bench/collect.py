#!/usr/bin/env python3
"""Turn the readings of the experiments into one file with results.

    bench/collect.py READINGS.jsonl... > bench/results/NAME.json
    bench/collect.py --table bench/results/NAME.json

Only numbers and fixed words are taken over: no paths, no process names, no
environment. Refuses to mix readings of different versions of the program, and
readings of code that was not committed. An experiment may have been changed
between two of them, so each names its own commit. Readings from before the
repository was published say "pre-release build" there instead.
"""

import json
import re
import statistics
import sys


def load(path):
    lines = [json.loads(line) for line in open(path)]
    code = next(line for line in lines if line["what"] == "code")
    if code["changed"]:
        sys.exit(f"{code['experiment']}: the code was not committed, so nobody could repeat this")
    checks = [line for line in lines if line["what"] == "check"]
    results = {}
    for line in lines:
        if line["what"] == "results":
            results.update({k: v for k, v in line.items() if k not in ("at", "what")})
        elif line["what"] == "audit":
            results["signals"] = {"sent": line["sent"], "to anyone else": line["wrong"]}
        elif line["what"] == "batch":
            part = results.setdefault(line["how"], {"seconds that a job waited": [], "seconds until all were done": []})
            part["seconds that a job waited"] += [round(wait, 2) for wait in line["waits"]]
            part["seconds until all were done"].append(round(line["total"], 2))
    return code, {
        "experiment": code["experiment"],
        "commit": code["commit"],
        "checks": len(checks),
        "failed": sorted({line["text"] for line in checks if not line["passed"]}),
        "results": results,
    }


def rows(name, value):
    if isinstance(value, dict):
        for key, inner in value.items():
            yield from rows(f"{name}: {key}".replace("_", " "), inner)
    elif isinstance(value, list) and value and all(isinstance(v, (int, float)) for v in value):
        yield name, len(value), f"{statistics.median(value):g}", f"{max(value):g}"
    else:
        yield name, "", value, ""


def table(data):
    machine = data["machine"]
    print(f"{machine['chip']}, {machine['memory_gb']} GB, macOS {machine['macos']}\n")
    for run in data["runs"]:
        commit = run.get("commit", data.get("commit"))
        if re.fullmatch("[0-9a-f]{40}", commit):
            commit = f"commit {commit[:7]}"
        print(f"### {run['experiment']}: {run['checks']} checks, {len(run['failed'])} kinds failed, {commit}\n")
        print("| | times | value or median | longest |\n|---|---|---|---|")
        for part, value in run["results"].items():
            for name, times, middle, most in rows(part, value):
                print(f"| {name} | {times} | {middle} | {most} |")
        print()


def main():
    if sys.argv[1:2] == ["--table"]:
        return table(json.load(open(sys.argv[2])))
    if not sys.argv[1:]:
        sys.exit(__doc__)
    codes, runs = zip(*map(load, sys.argv[1:]))
    if len({c["program"] for c in codes}) != 1:
        sys.exit("these readings are of different versions of the program")
    json.dump({"program_sha256": codes[0]["program"], "machine": codes[0]["machine"], "runs": runs}, sys.stdout, indent=1)
    print()


if __name__ == "__main__":
    main()
