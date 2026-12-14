#!/bin/bash
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME=/root
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(printf '41%.0s' {1..32})
if [[ $# != 2 && !( $# == 3 && $3 == --unread-stderr ) ]]; then
  echo 'usage: busy-detach.sh INSTALLED_TIDEFSCTL PRIVATE_SCRATCH [--unread-stderr]' >&2; exit 2
fi
B=$(realpath -e -- "$1"); test -f "$B" && test -x "$B"
[[ $(id -u) == 0 && $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
test -c /dev/ublk-control; test -z "$(ls -A /sys/class/ublk-char)"; ! compgen -G '/sys/block/ublkb*' >/dev/null
umask 077; D=$(mktemp -d "$(realpath -e -- "$2")/busy-detach.XXXXXXXX")
echo "case: $D"; exec >"$D/result.log" 2>&1
sha256sum "$B"; cd "$D"
img="$D/member"; pool="s4busy${D##*.}"; L=; owner=; name=; dev=; previous_seq=0
sink=
owned() { [[ -n $owner && $(readlink "/proc/$owner/exe" 2>/dev/null) == "$B" ]]; }
cleanup() {
  local rc=$?; trap - EXIT; set +e
  if [[ -n ${held:-} ]]; then exec {held}<&-; unset held; fi
  if [[ -n $owner ]]; then
    if owned; then kill -TERM "$owner"; for ((i=0;i<120;i++)); do kill -0 "$owner" 2>/dev/null || break; sleep .1; done; if owned; then kill -KILL "$owner"; fi; fi
    wait "$owner" || :
  fi
  if [[ -n $sink ]]; then exec {sink}>&-; fi
  if [[ -n $name && -e /sys/block/$name ]] || [[ -n $(ls -A /sys/class/ublk-char) ]]; then rc=1
  elif [[ -n $L ]]; then
    if [[ $(losetup -n -O BACK-FILE "$L") == "$img" ]]; then losetup -d "$L" || rc=1; else rc=1; fi
    [[ -z $(losetup -j "$img") ]] || rc=1
  fi
  if ((rc == 0)) && [[ -z $(losetup -j "$img") ]]; then rm -- "$img" || rc=1; fi
  printf 'CASE-EXIT=%s\n' "$rc"; exit "$rc"
}
trap cleanup EXIT; trap 'exit 143' TERM
fallocate -l 768M "$img"; L=$(losetup --find --show "$img"); udevadm settle --timeout=10; test "$(losetup -n -O BACK-FILE "$L")" = "$img"
"$B" pool create --no-mount --zero "$pool" --devices "$L" --json >create.json
"$B" volume create "$pool/vol" --size 67108864 --devices "$L"
attach() {
  local phase=$1 bytes=$2 seq
  local log="attach-$phase.log"
  name=; dev=; test -z "$(ls -A /sys/class/ublk-char)"
  # The first readiness probe can run before the child opens its output.
  : >"$log"
  if [[ -n $sink && $phase == seed ]]; then
    "$B" block attach "$pool/vol" --devices "$L" --queue-depth 8 --drain-deadline-secs 5 >>"$log" 2>&"$sink" & owner=$!
  else
    "$B" block attach "$pool/vol" --devices "$L" --queue-depth 8 --drain-deadline-secs 5 >>"$log" 2>&1 & owner=$!
  fi
  for ((i=0;i<450;i++)); do
    if ! kill -0 "$owner" 2>/dev/null; then cat "$log"; return 1; fi
    if [[ -n $sink && $phase == seed ]]; then
      for node in /sys/block/ublkb*; do
        if [[ -r $node/size ]] && [[ $(<"$node/size") == "$((bytes / 512))" ]]; then name=${node##*/}; break; fi
      done
    else
      name=$(sed -nE 's@^tidefs ublk carrier: serving /dev/(ublkb[0-9]+)$@\1@p' "$log")
    fi
    if [[ $name =~ ^ublkb[0-9]+$ && -b /dev/$name && -e /sys/block/$name ]]; then dev=/dev/$name; break; fi
    sleep .1
  done
  if [[ -z $dev ]]; then echo "ATTACH-READINESS-TIMEOUT $phase"; return 1; fi
  owned; test "$(timeout 5 blockdev --getsize64 "$dev")" = "$bytes"
  seq=$(cat "/sys/block/$name/diskseq"); [[ $seq =~ ^[0-9]+$ ]] && ((seq > previous_seq)); previous_seq=$seq
  printf 'ATTACHED %s %s bytes=%s diskseq=%s\n' "$phase" "$dev" "$bytes" "$seq"
}
close_owner() {
  local phase=$1
  owned; kill -TERM "$owner"
  for ((i=0;i<350;i++)); do kill -0 "$owner" 2>/dev/null || break; sleep .1; done
  if kill -0 "$owner" 2>/dev/null; then return 1; fi
  wait "$owner"; owner=; test ! -e "/sys/block/$name"; test -z "$(ls -A /sys/class/ublk-char)"
  "$B" pool status "$pool" --devices "$L" --json >"export-$phase.json"
  python3 -c 'import json,sys; assert json.load(open(sys.argv[1]))["state"]=="EXPORTED"' "export-$phase.json"
}
seed() {
  timeout --kill-after=4 15 python3 -I - "$dev" "$1" <<'PY'
import os, sys
with open(sys.argv[1], 'r+b', buffering=0) as f:
    for i, marker in ((0, 0x31), (1048576, int(sys.argv[2]))):
        assert os.pwrite(f.fileno(), bytes([marker]) * 4096, i) == 4096
    os.fsync(f.fileno())
PY
}
check() {
  timeout --kill-after=4 15 python3 -I - "$dev" "$1" <<'PY'
import hashlib, os, sys
with open(sys.argv[1], 'rb', buffering=0) as f:
    got = os.pread(f.fileno(), 1052672, 0)
expected = b'\x31' * 4096 + bytes(1048576 - 4096) + bytes([int(sys.argv[2])]) * 4096
assert got == expected, (len(got), hashlib.sha256(got).hexdigest())
print('EXACT', len(got), hashlib.sha256(got).hexdigest())
PY
}
if [[ ${3:-} == --unread-stderr ]]; then
  mkfifo "$D/stderr.fifo"
  exec {sink}<>"$D/stderr.fifo"
  python3 -I - "$D/stderr.fifo" <<'PY'
import errno, fcntl, os, sys
with os.fdopen(os.open(sys.argv[1], os.O_WRONLY | os.O_NONBLOCK), 'wb', buffering=0) as pipe:
    capacity = fcntl.fcntl(pipe, fcntl.F_GETPIPE_SZ)
    assert pipe.write(b'x' * capacity) == capacity
    try:
        os.write(pipe.fileno(), b'x')
    except BlockingIOError as e:
        assert e.errno == errno.EAGAIN
    else:
        raise AssertionError('stderr pipe was not full')
    print('STDERR-FULL', capacity)
PY
fi
attach seed 67108864; seed 66; check 66
id=${name#ublkb}; exec {held}<>"$dev"
[[ -b /proc/$$/fd/$held && $(stat -Lc '%t:%T' "/proc/$$/fd/$held") == "$(stat -Lc '%t:%T' "$dev")" ]]
printf 'LINUX-OPENER fd=%s diskseq=%s dev=%s\n' "$held" "$previous_seq" "$dev"
rc=0; timeout --kill-after=4 10 "$B" block detach "$id" >detach-busy.log 2>&1 || rc=$?
printf 'BUSY-NUMERIC-DETACH-EXIT=%s\n' "$rc"; cat detach-busy.log
same=0
if owned && [[ -b $dev && -e /sys/block/$name/diskseq ]] && [[ $(cat "/sys/block/$name/diskseq") == "$previous_seq" ]] && timeout 4 blockdev --getsize64 "$dev" | grep -Fxq 67108864 && check 66; then same=1; fi
printf 'BUSY-CARRIER-PRESERVED=%s\n' "$same"
if ((same == 0)); then
    test ! -f "/sys/block/$name/diskseq" || cat "/sys/block/$name/diskseq"
    tail -25 attach-seed.log
fi
if ((same)); then
    timeout --kill-after=4 15 python3 -I - "$dev" <<'PY'
import os, sys
with open(sys.argv[1], 'r+b', buffering=0) as f:
    assert os.pwrite(f.fileno(), b'\x53' * 4096, 1048576) == 4096
    os.fsync(f.fileno())
PY
    check 83
fi
exec {held}<&-; unset held
if ((rc == 0 || rc >= 124 || same == 0)); then
    echo BUSY-NUMERIC-DETACH-FAILED-SAFE-REFUSAL; exit 42
fi
close_owner seed
if [[ -n $sink ]]; then
  uuid=$(python3 -c 'import json; print(json.load(open("create.json"))["pool_guid"].replace("-", ""))')
  [[ $uuid =~ ^[0-9a-f]{32}$ && ! -e /run/tidefs/import/$uuid && ! -e /run/tidefs/pools/$uuid/ublk-disk ]]
  echo UNREAD-STDERR-EXPORTED-WITHOUT-RECORDS
fi
attach reopen 67108864; check 83; close_owner reopen
echo NAMED-UBLK-BUSY-NUMERIC-DETACH-PASS
