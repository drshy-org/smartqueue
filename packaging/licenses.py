#!/usr/bin/env python3
"""The licenses of everything that is built into the program. licenses.py PLATFORM

Asks Cargo what that is, and takes the texts from the packages themselves. Fails
if one of them brings none.
"""

import json
import pathlib
import subprocess
import sys



def main():
    said = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", sys.argv[1]],
                          stdout=subprocess.PIPE, check=True).stdout
    data = json.loads(said)
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    root = next(p["id"] for p in data["packages"] if p["name"] == "smartqueue")
    seen, todo = set(), [root]
    while todo:
        one = todo.pop()
        if one not in seen:
            seen.add(one)
            todo += [d["pkg"] for d in nodes[one]["deps"] if any(k["kind"] is None for k in d["dep_kinds"])]
    print("smartqueue is built with the Rust standard library (MIT OR Apache-2.0,\n"
          "https://github.com/rust-lang/rust) and with SQLite, which is in the public domain\n"
          "(https://sqlite.org/copyright.html), and with these packages:\n")
    parts, without = [], []
    for package in sorted((packages[i] for i in seen - {root}), key=lambda p: (p["name"], p["version"])):
        title = f"{package['name']} {package['version']}, {package['license']}"
        print(f"  {title}")
        folder = pathlib.Path(package["manifest_path"]).parent
        files = sorted(f for f in folder.iterdir()
                       if f.is_file() and f.name.upper().startswith(("LICENSE", "LICENCE", "COPYING", "UNLICENSE", "NOTICE")))
        if not files:
            without.append(title)
        texts = "\n\n".join(f.read_text(encoding="utf-8").strip() for f in files)
        parts.append(f"{'=' * 78}\n{title}\n{package.get('repository') or ''}\n{'=' * 78}\n\n{texts}\n")
    if without:
        sys.exit("no text of a license in: " + "; ".join(without))
    print("\n\n" + "\n\n".join(parts))


if __name__ == "__main__":
    main()
