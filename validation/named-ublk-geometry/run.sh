#!/bin/bash
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME=/root
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(printf '41%.0s' {1..32})
if [[ $# != 2 ]]; then
  echo 'usage: run.sh INSTALLED_TIDEFSCTL PRIVATE_SCRATCH' >&2; exit 2
fi
B=$(realpath -e -- "$1"); test -f "$B" && test -x "$B"
[[ $(id -u) == 0 && $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
test -c /dev/ublk-control; test -z "$(ls -A /sys/class/ublk-char)"; ! compgen -G '/sys/block/ublkb*' >/dev/null
umask 077; D=$(mktemp -d "$(realpath -e -- "$2")/geometry.XXXXXXXX")
echo "case: $D"; exec >"$D/result.log" 2>&1
sha256sum "$B"; cd "$D"
img="$D/member"; pool="s4geo${D##*.}"; L=; owner=; name=; dev=; previous_seq=0
owned() { [[ -n $owner && $(readlink "/proc/$owner/exe" 2>/dev/null) == "$B" ]]; }
cleanup() {
  local rc=$?; trap - EXIT; set +e
  if [[ -n ${held:-} ]]; then exec {held}<&-; unset held; fi
  if [[ -n $owner ]]; then
    if owned; then kill -TERM "$owner"; for ((i=0;i<120;i++)); do kill -0 "$owner" 2>/dev/null || break; sleep .1; done; if owned; then kill -KILL "$owner"; fi; fi
    wait "$owner" || :
  fi
  if [[ -n $name && -e /sys/block/$name ]] || [[ -n $(ls -A /sys/class/ublk-char) ]]; then rc=1
  elif [[ -n $L ]]; then
    if [[ $(losetup -n -O BACK-FILE "$L") == "$img" ]]; then losetup -d "$L" || rc=1; else rc=1; fi
    [[ -z $(losetup -j "$img") ]] || rc=1
  fi
  if ((rc == 0)); then rm -- "$img" || rc=1; fi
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
  "$B" block attach "$pool/vol" --devices "$L" --queue-depth 8 --drain-deadline-secs 5 >>"$log" 2>&1 & owner=$!
  for ((i=0;i<450;i++)); do
    if ! kill -0 "$owner" 2>/dev/null; then cat "$log"; return 1; fi
    name=$(sed -nE 's@^tidefs ublk carrier: serving /dev/(ublkb[0-9]+)$@\1@p' "$log")
    if [[ $name =~ ^ublkb[0-9]+$ && -b /dev/$name && -e /sys/block/$name ]]; then dev=/dev/$name; break; fi
    sleep .1
  done
  test -n "$dev"; owned; test "$(blockdev --getsize64 "$dev")" = "$bytes"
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
check_bytes() {
  python3 -I - "$dev" "$1" "$2" <<'PY'
import hashlib, sys
path, length, phase = sys.argv[1:]
want = bytearray(int(length))
want[0:4096] = b'\x11' * 4096
if phase == 'seed':
    want[1064960:1069056] = b'\x22' * 4096
    want[2097152:2101248] = b'\x33' * 4096
with open(path, 'rb', buffering=0) as f:
    actual = f.read(len(want))
    if phase in ('shrink', 'regrow'):
        assert f.read(4096) == b'', 'read returned data beyond device capacity'
assert actual == want, (phase, len(actual), hashlib.sha256(actual).hexdigest())
print('EXACT', phase, len(actual), hashlib.sha256(actual).hexdigest())
PY
}
resize() {
  local phase=$1 bytes=$2
  "$B" volume resize "$pool/vol" --devices "$L" --size "$bytes" --json >"resize-$phase.json"
  python3 -c 'import json,sys; j=json.load(open(sys.argv[1])); assert j["ok"] is True and j["size"]==int(sys.argv[2]); print(j)' "resize-$phase.json" "$bytes"
}
attach seed 67108864
python3 -I - "$dev" <<'PY'
import os, sys
with open(sys.argv[1], 'r+b', buffering=0) as f:
    for offset, byte in [(0, 0x11), (1064960, 0x22), (2097152, 0x33)]:
        assert os.pwrite(f.fileno(), bytes([byte]) * 4096, offset) == 4096
    os.fsync(f.fileno())
PY
# Keep an opener across the admin request; it must not change this device.
exec {held}<"$dev"
rc=0; "$B" volume resize "$pool/vol" --devices "$L" --size 1052672 --json >resize-busy.log 2>&1 || rc=$?
cat resize-busy.log; test "$rc" != 0
python3 -I - "$pool" <<'PYREFUSAL'
import json, sys
with open('resize-busy.log') as f:
    j = json.load(f)
assert j['ok'] is False and j['owner_required'] is True, j
assert j['operation'] == 'resize' and j['pool_name'] == sys.argv[1], j
assert "volume 'vol' is actively exported by this live owner; close the block export before mutation" in j['error'], j
PYREFUSAL
owned; test "$(blockdev --getsize64 "$dev")" = 67108864; test "$(cat "/sys/block/$name/diskseq")" = "$previous_seq"; check_bytes 4194304 seed
exec {held}<&-; unset held
close_owner seed

# Only an explicit discard can make this mapped tail eligible for shrink.
before=$(sha256sum -- "$img")
rc=0; "$B" volume resize "$pool/vol" --devices "$L" --size 1052672 --json >resize-mapped-tail.json || rc=$?
test "$rc" = 1
python3 -I - <<'PYREFUSAL'
import json
with open('resize-mapped-tail.json') as f:
    j = json.load(f)
assert j['ok'] is False and j['operation'] == 'resize', j
assert 'shrink would remove mapped tail blocks' in j['error'], j
print('OFFLINE-MAPPED-TAIL-REFUSED')
PYREFUSAL
test "$(sha256sum -- "$img")" = "$before"
attach discard 67108864; check_bytes 4194304 seed
timeout --kill-after=4 15 blkdiscard --offset 1052672 --length $((4194304 - 1052672)) "$dev"
check_bytes 4194304 discard; close_owner discard

resize shrink 1052672; attach shrink 1052672; check_bytes 1052672 shrink; close_owner shrink
resize regrow 4194304; attach regrow 4194304; check_bytes 4194304 regrow; close_owner regrow
echo NAMED-UBLK-OFFLINE-GEOMETRY-PASS
