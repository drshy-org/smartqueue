#!/bin/sh
# Build what a release needs, see README.md here. Publishes nothing.
#
#   ADDRESS=...   where the files will be, only to try them out from elsewhere
set -eu
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
address=${ADDRESS:-https://github.com/drshy-org/smartqueue/releases/download/v$version}
platform=aarch64-apple-darwin
name=smartqueue-$version-macos-arm64
target=${CARGO_TARGET_DIR:-target}

# Paths of this machine end up in the messages of a panic. The last one that fits
# wins, so the shortest comes first. The separator allows spaces in them.
separator=$(printf '\037')
flags=--remap-path-prefix=$HOME=/home
for pair in "${CARGO_HOME:-$HOME/.cargo}=/cargo" "$(rustc --print sysroot)=/rust" "$PWD=/smartqueue"; do
    flags="$flags$separator--remap-path-prefix=$pair"
done

# `--target` keeps this build apart from the usual one.
env -u RUSTFLAGS CARGO_ENCODED_RUSTFLAGS="$flags" MACOSX_DEPLOYMENT_TARGET=14.0 \
    cargo build --release --locked --package smartqueue --target "$platform"

new=$(mktemp -d "${TMPDIR:-/tmp}/smartqueue-dist.XXXXXX")
trap 'rm -rf "$new"' EXIT
mkdir "$new/$name" "$new/dist"
install -m 755 "$target/$platform/release/smartqueue" "$new/$name/smartqueue"
install -m 644 LICENSE CHANGELOG.md "$new/$name/"
python3 packaging/licenses.py "$platform" > "$new/$name/THIRD-PARTY.txt"

# Neither the name of the user nor the time of the build goes into the archive.
find "$new/$name" -exec touch -h -t 202601010000 {} +
(cd "$new" && COPYFILE_DISABLE=1 tar --format ustar --no-xattrs --no-mac-metadata \
    --uid 0 --gid 0 --uname '' --gname '' -cf - \
    "$name/CHANGELOG.md" "$name/LICENSE" "$name/THIRD-PARTY.txt" "$name/smartqueue") |
    gzip -n -9 > "$new/dist/$name.tar.gz"
sum=$(shasum -a 256 "$new/dist/$name.tar.gz" | cut -d ' ' -f 1)

for file in install.sh smartqueue.rb; do
    sed -e "s|{{VERSION}}|$version|g" -e "s|{{SHA256}}|$sum|g" -e "s|{{ADDRESS}}|$address|g" \
        "packaging/$file.in" > "$new/dist/$file"
done
chmod 755 "$new/dist/install.sh"

python3 packaging/check.py "$new/$name" "$new/dist"
rm -rf dist
mv "$new/dist" dist
echo "$sum  dist/$name.tar.gz"
