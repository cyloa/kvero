#!/bin/sh
# Lists the crates a change to Cargo.lock brings in or updates that run code while building:
# a build script, which cargo runs before compiling the crate, or a procedural macro, which the
# compiler runs. Both run with the rights of whoever builds, and in an editor's rust-analyzer as
# soon as the project is opened, so a dependency update is read there first. For a build script
# that changed, the script prints the diff of the build script itself; for a macro, the command
# that shows the whole diff.
#
#   sh contrib/build-code-changes.sh          # Cargo.lock against the last commit's
#   sh contrib/build-code-changes.sh <rev>    # against the one at <rev>
#
# Needs git, cargo, curl, tar and sha256sum (or shasum). Old versions that are no longer in
# cargo's cache are downloaded from crates.io and checked against the checksum in the old
# Cargo.lock. Nothing of a crate is run: cargo fetch only downloads and unpacks.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
rev=${1:-HEAD}
registry="${CARGO_HOME:-$HOME/.cargo}/registry/src"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM

# The crates.io packages of a Cargo.lock, as `name version checksum`, one per line.
lock_entries() {
    awk '
        function flush() {
            if (name != "" && source ~ /^"registry\+/) print name, version, checksum
            name = ""; version = ""; source = ""; checksum = ""
        }
        /^\[\[package\]\]/ { flush(); next }
        /^name = /     { gsub(/"/, "", $3); name = $3 }
        /^version = /  { gsub(/"/, "", $3); version = $3 }
        /^source = /   { source = $3 }
        /^checksum = / { gsub(/"/, "", $3); checksum = $3 }
        END { flush() }
    ' | sort
}

sha256() {
    if command -v sha256sum > /dev/null; then sha256sum "$1" | cut -d' ' -f1
    else shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

# The unpacked source of `name version`: from cargo's cache, or downloaded into the work
# folder and checked against `checksum`. Prints nothing when it cannot be had.
source_of() {
    for dir in "$registry"/*/"$1-$2"; do
        if [ -f "$dir/Cargo.toml" ]; then echo "$dir"; return; fi
    done
    crate="$work/$1-$2.crate"
    curl -sSfL "https://static.crates.io/crates/$1/$1-$2.crate" -o "$crate" 2> /dev/null || return 0
    if [ "$(sha256 "$crate")" != "$3" ]; then
        echo "  $1 $2: the download does not match Cargo.lock's checksum, not used" >&2
        return 0
    fi
    mkdir -p "$work/src"
    tar -xzf "$crate" -C "$work/src"
    echo "$work/src/$1-$2"
}

# The build script of the crate in folder $1, relative to it, or nothing. A manifest names it
# (`build = "..."`, or `build = false` for none); one that does not has build.rs if the file is
# there, as cargo decides.
build_script() {
    named=$(awk '/^\[package\]/ { p = 1; next } /^\[/ { p = 0 }
                 p && /^build *=/ { sub(/^build *= */, ""); gsub(/"/, ""); print }' "$1/Cargo.toml")
    case "$named" in
        false) ;;
        # An `if`, not `&&`: without the file the function returns 0, as `set -e` would stop
        # the script at the assignment that calls it.
        "") if [ -f "$1/build.rs" ]; then echo build.rs; fi ;;
        *) echo "$named" ;;
    esac
}

proc_macro() {
    grep -Eq '^proc-macro *= *true' "$1/Cargo.toml"
}

# The build script's code: its file, or its folder when it lives in one of its own
# (aws-lc-sys's `builder/main.rs` and the modules beside it).
build_code() {
    case "$1" in
        */*) dirname "$1" ;;
        *) echo "$1" ;;
    esac
}

git -C "$root" show "$rev:Cargo.lock" | lock_entries > "$work/old"
lock_entries < "$root/Cargo.lock" > "$work/new"
(cd "$root" && cargo fetch --locked --quiet)

cut -d' ' -f1,2 "$work/old" > "$work/old.keys"
cut -d' ' -f1,2 "$work/new" > "$work/new.keys"
comm -13 "$work/old.keys" "$work/new.keys" > "$work/changed"

total=$(wc -l < "$work/changed" | tr -d ' ')
flagged=0
while read -r name version; do
    sum=$(awk -v n="$name" -v v="$version" '$1 == n && $2 == v { print $3 }' "$work/new")
    new=$(source_of "$name" "$version" "$sum")
    if [ -z "$new" ]; then
        echo "$name $version: source not found, review it by hand"
        flagged=$((flagged + 1))
        continue
    fi
    script=$(build_script "$new")
    macro=no
    proc_macro "$new" && macro=yes
    [ -n "$script" ] || [ "$macro" = yes ] || continue
    flagged=$((flagged + 1))

    # The version it replaces: one of the same name that the update removed.
    old_version=$(awk -v n="$name" '$1 == n { print $2 }' "$work/old" |
        while read -r v; do grep -qx "$name $v" "$work/new.keys" || echo "$v"; done | tail -n 1)

    kinds=""
    [ -n "$script" ] && kinds="build script $script"
    [ "$macro" = yes ] && kinds="${kinds:+$kinds, }procedural macro"

    echo
    if [ -z "$old_version" ]; then
        echo "== $name $version: NEW, $kinds"
        echo "   read it whole: cargo vet inspect $name $version"
        continue
    fi
    echo "== $name $old_version -> $version: $kinds"
    old_sum=$(awk -v n="$name" -v v="$old_version" '$1 == n && $2 == v { print $3 }' "$work/old")
    old=$(source_of "$name" "$old_version" "$old_sum")
    if [ "$macro" = yes ]; then
        echo "   the macro's whole code changed with it: cargo vet diff $name $old_version $version"
    fi
    [ -n "$script" ] || continue
    if [ -z "$old" ]; then
        echo "   old source not found: cargo vet diff $name $old_version $version"
        continue
    fi
    old_script=$(build_script "$old")
    if [ -z "$old_script" ]; then
        echo "   the build script is NEW in this version: read $new/$script"
        continue
    fi
    code=$(build_code "$script")
    if diff -ru "$old/$(build_code "$old_script")" "$new/$code" > "$work/diff"; then
        echo "   build script unchanged"
    else
        sed "s|$old/||; s|$new/||" "$work/diff"
    fi
done < "$work/changed"

echo
echo "$total crate versions added or changed against $rev, $flagged of them run code at build time"
