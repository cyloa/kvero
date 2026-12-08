#!/bin/sh
# Checks the crates in vendor/ against the RustSec advisories, which `cargo deny check` cannot:
# a crate built from a path is not matched to its crates.io name and version, so an advisory
# against russh or tiberius would never show there. This script reads the name and version of
# each patched copy, resolves those exact versions from crates.io in a throwaway project, runs
# `cargo deny check advisories` on it, and reports what concerns the vendored crates themselves.
# Their dependencies are ours too, and the main check covers them.
#
#   sh contrib/vendor-advisories.sh
#
# Needs cargo and cargo-deny, and the network for the crates.io index and the advisory database.
# Exits 1 when a vendored crate has an advisory, a yanked version or an unmaintained notice.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT INT TERM

# The `name` and `version` of a manifest's [package] table, as `name version`.
package() {
    awk '/^\[package\]/ { p = 1; next } /^\[/ { p = 0 }
         p && /^name *=/ { gsub(/"/, "", $3); n = $3 }
         p && /^version *=/ { gsub(/"/, "", $3); v = $3 }
         END { print n, v }' "$1"
}

names=""
deps=""
for manifest in "$root"/vendor/*/Cargo.toml; do
    set -- $(package "$manifest")
    names="$names $1"
    deps="$deps$1 = { version = \"=$2\", default-features = false }
"
    echo "vendor: $1 $2"
done

mkdir "$work/src"
echo 'fn main() {}' > "$work/src/main.rs"
cat > "$work/Cargo.toml" <<EOF
[package]
name = "kvero-vendor-advisories"
version = "0.0.0"
edition = "2021"
publish = false

[dependencies]
$deps
EOF

(cd "$work" && cargo generate-lockfile --quiet)

# cargo-deny writes one JSON diagnostic per line, on stderr; the crate a diagnostic is about is
# the first `Krate` in its `graphs`. It exits non-zero on any finding in the whole tree, which
# is filtered below, so its status is not the result.
(cd "$work" && cargo deny --format json check advisories 2> deny.json) || true

found=0
for name in $names; do
    hits=$(grep "\"graphs\":\[{\"Krate\":{\"name\":\"$name\"," "$work/deny.json" || true)
    [ -n "$hits" ] || continue
    found=1
    echo "$hits" | while IFS= read -r line; do
        code=$(echo "$line" | sed -n 's/.*"code":"\([^"]*\)".*/\1/p')
        id=$(echo "$line" | sed -n 's/.*"id":"\(RUSTSEC-[^"]*\)".*/\1/p')
        title=$(echo "$line" | sed -n 's/.*"title":"\([^"]*\)".*/\1/p')
        echo "$name: $code ${id:-} ${title:-}"
    done
done

if [ "$found" = 0 ]; then
    echo "vendored crates: no advisories"
fi
exit "$found"
