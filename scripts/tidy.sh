#!/bin/sh
# Cargo starts programs through this, see .cargo/config.toml. A test program
# gets somebody who ends what it leaves behind, see testkit/src/bin/tidy.rs.
# Everything else simply runs.

# Cargo, who waits for us. If it is gone later, somebody else is named here.
starter=$PPID

name=${1##*/}
hash=${name##*-}
case "$name" in
    # Only test programs are called like this: a dash and 16 digits.
    *-????????????????) ;;
    *) exec "$@" ;;
esac
case "$hash" in
    *[!0-9a-f]*) exec "$@" ;;
esac

# FOLDER/PROFILE/deps/NAME, or FOLDER/PROFILE/build/PACKAGE/HASH/out/NAME with a
# newer Cargo.
place=${1%/*}
case "$place" in
    */deps) profile=${place%/deps} ;;
    */build/*/*/out) profile=${place%/build/*/*/out} ;;
    *)
        echo "scripts/tidy.sh: nobody looks after $1, because its folder is unknown" >&2
        exec "$@"
        ;;
esac
folder=${profile%/*}

# Cargo is asked once in each run, for the first test program. Somebody may go on
# working while the tests run, and what they are writing need not compile.
answer=$folder/.tidy
# shellcheck disable=SC2046 # without the spaces that ps adds
asked=$(echo "$starter" $(/bin/ps -o lstart= -p "$starter"))
tidy=
if [ -f "$answer" ]; then
    { read -r before && read -r path; } <"$answer"
    if [ "$before" = "$asked" ]; then
        tidy=$path
    fi
fi
if [ ! -x "$tidy" ]; then
    tidy=$("${CARGO:-cargo}" run --quiet --package testkit --bin tidy --target-dir "$folder" -- --where) || exit 1
    printf '%s\n%s\n' "$asked" "$tidy" >"$answer"
fi
exec "$tidy" --for "$starter" "$@"
