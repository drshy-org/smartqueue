# Packages

    packaging/build.sh

builds the program for others and puts into `dist/` what a release needs:

| | |
|---|---|
| `smartqueue-VERSION-macos-arm64.tar.gz` | the program, the license, the changes, and the licenses of what is built into it |
| `install.sh` | the command for people without Homebrew, for exactly this version, from `install.sh.in` |
| `smartqueue.rb` | the formula, for `Formula/` in the repository `drshy-org/homebrew-tap`, from `smartqueue.rb.in` |

The program is built for macOS 14 and later. The paths of the machine that builds
it are taken out, and `check.py` looks at everything in `dist/` afterwards: if the
name of the user, of the machine or any path in a home folder is still in there,
the build fails and `dist/` is not made.

Both `install.sh` and the formula carry the SHA-256 of the archive. So the three
files belong together: always publish them from the same build.

What the sum is good for: it notices a download that was damaged or cut off, and an
archive that was exchanged later, as long as `install.sh` or the formula is still the
old one. It does not help against somebody who can change the release itself: they
can change `install.sh` as well, because both are in the same place. The formula is
in a repository of its own, so there both would have to be changed.

`try-install.py` goes through all of it on a Mac that has never seen the program:
Homebrew and the command, `setup`, a job, the tools for other programs, `uninstall`,
and whether anything is left. The workflow `try-install` does that on the newest macOS,
and if you say so on the oldest as well, or with what has been released. It is
started by hand.
