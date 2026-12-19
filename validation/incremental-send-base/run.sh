#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
ctl=$(realpath "$1")
mkdir "$2"
cd "$2"
mode=${3:-candidate}
case "$mode" in candidate|baseline) ;; *) exit 2 ;; esac
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(python3 -c 'import secrets; print(secrets.token_hex(32))')
name=incbase
member="$PWD/member"
mkdir mnt
truncate -s 64M "$member"
child=
cleanup() {
    if mountpoint -q mnt; then umount mnt || umount -l mnt; fi
    if [[ -n "$child" ]]; then kill "$child" 2>/dev/null || true; wait "$child" 2>/dev/null || true; fi
}
trap cleanup EXIT
start() {
    local phase=$1
    shift
    "$ctl" pool import "$name" --foreground --exit-on-unmount --mountpoint "$PWD/mnt" "$@" --devices "$member" > "mount-$phase.log" 2>&1 &
    child=$!
    for ((n=0; n<200; n++)); do
        if mountpoint -q mnt; then return; fi
        if ! kill -0 "$child"; then cat "mount-$phase.log"; return 3; fi
        sleep .05
    done
    cat "mount-$phase.log"; return 3
}
stop() { "$ctl" pool export "$name"; wait "$child"; child=; }
update() {
    python3 - "$1" <<'PY'
import os, sys
with open('mnt/file', 'wb') as stream:
    stream.write(sys.argv[1].encode()); stream.flush(); os.fsync(stream.fileno())
fd = os.open('mnt', os.O_RDONLY | os.O_DIRECTORY)
try:
    os.fsync(fd)
finally:
    os.close(fd)
PY
}
reject() {
    local expect=$1 key=$2
    shift 2
    local rc=0
    "$ctl" snapshot send "$name" --incremental --from-root "$key" --output "$PWD/rejected.vfs" "$@" > refusal.log 2>&1 || rc=$?
    cat refusal.log
    test "$rc" = 1
    grep -F "$expect" refusal.log
    test ! -e rejected.vfs
}

uname -r
sha256sum "$ctl"
"$ctl" pool create "$name" --file-devices --no-mount --devices "$member"
start writable
before='tidefs incremental base payload'
after='tidefs incremental change bytes'
update "$before"
"$ctl" snapshot send "$name" --output "$PWD/base.vfs"
python3 - "$before" <<'PY'
from pathlib import Path
import sys
stream = Path('base.vfs').read_bytes()
assert stream[:8] == b'VFSSEND1' and sys.argv[1].encode() in stream
root = stream[12:]
Path('base.id').write_text((root[8:24] + root[40:48]).hex())
PY
base=$(cat base.id)
"$ctl" snapshot create "$name@base"
"$ctl" snapshot list "$name" | grep -F "'base'"
update "$after"
test "$(cat mnt/file)" = "$after"
if [[ "$mode" = baseline ]]; then
    reject 'from_root not found in live owner committed roots' "$base"
    stop
    exit
fi
bad=$(python3 - "$base" <<'PY'
import sys
value = bytearray.fromhex(sys.argv[1]); value[-1] ^= 1; print(value.hex())
PY
)
reject 'from_root not found in live owner committed roots' "$bad"
reject 'invalid --from-root' "€a"
"$ctl" snapshot send "$name" --incremental --from-root "$base" --output "$PWD/live.vfs"
"$ctl" snapshot send "$name" --format vfssend2 --incremental --from-root "$base" --output "$PWD/live.vfs2"
stop
"$ctl" snapshot send "$name" --incremental --from-root "$base" --output "$PWD/offline.vfs" --devices "$member"
cmp live.vfs offline.vfs
python3 - "$after" <<'PY'
from pathlib import Path
import sys
header_bytes = 12
# encode_committed_root_summary includes all four 32-byte fields, including
# intent coverage. The incremental base follows the full current summary.
summary_bytes = 208
start = header_bytes + summary_bytes
base = Path('base.vfs').read_bytes()[header_bytes:start]
assert len(base) == summary_bytes
for name in ('live.vfs', 'offline.vfs'):
    stream = Path(name).read_bytes()
    assert stream[:8] == b'VFSSEND1' and stream[start:start + summary_bytes] == base, name
    assert sys.argv[1].encode() in stream, name
    print(name, 'exact baseline summary and changed payload')
stream = Path('live.vfs2').read_bytes()
assert stream[:8] == b'VFSSEND2' and int.from_bytes(stream[10:12], 'little') & 1
assert stream[44:60] == base[8:24] and sys.argv[1].encode() in stream
PY
reject 'invalid --from-root' "€a" --devices "$member"
start destroy
"$ctl" snapshot destroy "$name@base"
reject 'from_root not found in live owner committed roots' "$base"
test "$(cat mnt/file)" = "$after"
stop
start readonly --read-only
test "$(cat mnt/file)" = "$after"
stop
sha256sum base.vfs live.vfs live.vfs2 offline.vfs
