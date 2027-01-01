#!/usr/bin/env python3
"""Nothing of the machine that has built a release may be in it. check.py FOLDER...

Looks into every file, and into every file of an archive, for the home folder and
the name of the user, the name of the machine, and any other path in a home
folder. Says where it has found something, and then fails.

A machine that is rented may call its user `runner`, like one of our own files. A
name that is a word in our source says nothing by itself, so then only paths count.
"""

import getpass
import pathlib
import platform
import re
import subprocess
import sys
import tarfile


def words():
    home = str(pathlib.Path.home())
    names = {home, getpass.getuser(), platform.node().split(".")[0]}
    for what in ("ComputerName", "LocalHostName"):
        names.add(subprocess.run(["/usr/sbin/scutil", "--get", what], stdout=subprocess.PIPE, text=True).stdout.strip())
    source = pathlib.Path(__file__).resolve().parent.parent / "src"
    own = "\n".join(f"{f.name}\n{f.read_text()}" for f in source.rglob("*.rs")).lower()
    usual = {name for name in names if name.lower() in own}
    if usual:
        print(f"{len(usual)} of the names of this machine are words in our source: only looked for in paths")
    # A shorter one could be a part of anything.
    return [name.encode() for name in names - usual if len(name) >= 4]


def found(data, unwanted):
    for word in unwanted:
        for hit in re.finditer(re.escape(word), data, re.IGNORECASE):
            yield "a name or a path of this machine", hit.start()
    # `/Users/me` is the example in the messages of the program itself.
    for hit in re.finditer(rb"/(Users|home)/(?!me\b)[A-Za-z0-9._-]+|/private/(tmp|var)/[A-Za-z0-9._-]+|/var/folders/", data):
        yield hit.group().decode(), hit.start()


def pieces(folder):
    for file in sorted(f for f in pathlib.Path(folder).rglob("*") if f.is_file()):
        yield file.name, file.read_bytes()
        if file.name.endswith(".tar.gz"):
            with tarfile.open(file) as archive:
                for one in archive:
                    # The owner is a part of each entry.
                    yield f"{file.name}: about {one.name}", repr((one.name, one.uid, one.gid, one.uname, one.gname, one.pax_headers)).encode()
                    if one.isfile():
                        yield f"{file.name}: {one.name}", archive.extractfile(one).read()


def main():
    unwanted, count, bad = words(), 0, 0
    # It has to find what it looks for, or its silence means nothing.
    assert all(list(found(b"x" + word + b"x", unwanted)) for word in unwanted) and list(found(b"/Users/" + b"somebody", []))
    for folder in sys.argv[1:]:
        for name, data in pieces(folder):
            count += 1
            for what, at in found(data, unwanted):
                bad += 1
                print(f"{name}, byte {at}: {what}", file=sys.stderr)
    if bad or not count:
        sys.exit(f"{bad} places in {count} files and entries name this machine or its user")
    print(f"nothing of this machine in {count} files and entries")


if __name__ == "__main__":
    main()
