#!/bin/bash
# Makes the KRL fixtures of crates/ssh/src/revoked/fixtures in the folder $1.
set -euo pipefail
out="$1"
mkdir -p "$out/work"
cd "$out/work"
for k in ca ca2 ca3 explicit sha1 sha256 fine; do
  ssh-keygen -q -t ed25519 -N '' -C "$k" -f "$k"
done
cert() {
  cp "$2.pub" "$1.pub"
  ssh-keygen -q -s "$3" -I "$4" -h -n test-server -z "$5" "$1.pub"
}
cert c-serial5 fine ca fine-5 5
cert c-serial15 fine ca fine-15 15
cert c-serial1003 fine ca fine-1003 1003
cert c-serial1004 fine ca fine-1004 1004
cert c-serial900000 fine ca fine-900000 900000
cert c-serial300000 fine ca fine-300000 300000
cert c-id fine ca revoked-id 0
cert c-serial3 fine ca fine 3
cert c-ca2-serial5 fine ca2 other-ca 5
cert c-ca3 fine ca3 lost-ca 77
cert c-explicit-key explicit ca explicit 4
{
  echo "serial: 5"
  echo "serial: 10-20"
  for s in 1000 1003 1005 1007 1010 1012 1015 1017 1020 1022 1025 1027 1030 1033 1036 1039 1042; do echo "serial: $s"; done
  echo "serial: 900000"
  echo "serial: 2000-500000"
  echo "id: revoked-id"
  echo "key: $(cat explicit.pub)"
  echo "sha1: $(cat sha1.pub)"
  echo "sha256: $(cat sha256.pub)"
  echo "key: $(cat ca3.pub)"
} > spec
ssh-keygen -k -f revoked.krl -s ca.pub spec
for f in ca ca2 ca3 explicit sha1 sha256 fine; do cp "$f.pub" "$out/"; done
for f in serial5 serial15 serial1003 serial1004 serial900000 serial300000 id serial3 ca2-serial5 ca3 explicit-key; do cp "c-$f-cert.pub" "$out/"; done
cp revoked.krl spec "$out/"
ssh-keygen -Q -l -f revoked.krl || true
