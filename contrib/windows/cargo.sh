#!/bin/sh
# Runs cargo for Windows (x86_64-pc-windows-gnu) in the kvero-test-windows container, built
# from the Dockerfile beside this script when it is missing:
#
#   contrib/windows/cargo.sh check --workspace --all-targets
#   contrib/windows/cargo.sh test -p kvero-platform        # the test binaries run under Wine
#
# The checkout is mounted at its own path. The crates, the build and the Wine prefix are kept
# in the volumes kvero-test-windows-{cargo,target,wine}, away from the machine's target/;
# `docker volume rm` them to start over. Each run's container is removed when it ends.
#
# Runs at once need a build and a Wine prefix each (two Wine servers on one prefix spoil it):
# KVERO_WINDOWS_SLOT=name gives them the volumes kvero-test-windows-{target,wine}-name.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
top=$(git -C "$here" rev-parse --show-toplevel)
image=kvero-test-windows:1
if ! docker image inspect "$image" >/dev/null 2>&1; then
    docker build -q -t "$image" --build-arg UID="$(id -u)" --build-arg GID="$(id -g)" "$here" >/dev/null
fi
slot=${KVERO_WINDOWS_SLOT:+-$KVERO_WINDOWS_SLOT}
tty=
[ -t 1 ] && tty=-t
exec docker run --rm -i $tty --name "kvero-test-windows-$$" \
    --user "$(id -u):$(id -g)" \
    -v kvero-test-windows-cargo:/cache/cargo \
    -v "kvero-test-windows-target$slot:/cache/target" \
    -v "kvero-test-windows-wine$slot:/cache/wine" \
    -v "$top:$top" -w "$top" \
    "$image" cargo "$@"
