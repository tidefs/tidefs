#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME=/root
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(printf '41%.0s' {1..32})
[[ $# == 2 && $(id -u) == 0 && $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
test -c /dev/ublk-control; test -z "$(ls -A /sys/class/ublk-char)"; ! compgen -G '/sys/block/ublkb*'
cli=$(realpath -e -- "$1"); test -x "$cli"
umask 077
work=$(mktemp -d "$(realpath -e -- "$2")/pack-output.XXXXXXXX")
echo "case: $work"
exec >"$work/result.log" 2>&1
cd "$work"
member=; owner=; dev=; backing="$work/backing"
cleanup() {
    local rc=$?; trap - EXIT; set +e
    if [[ -n $owner ]]; then
        if [[ $(readlink "/proc/$owner/exe" 2>/dev/null) == "$cli" ]]; then
            kill -TERM "$owner"
            for ((i=0;i<120;i++)); do kill -0 "$owner" 2>/dev/null || break; sleep .1; done
            if [[ $(readlink "/proc/$owner/exe" 2>/dev/null) == "$cli" ]]; then kill -KILL "$owner"; fi
        fi
        wait "$owner" || :
    fi
    if [[ -n $(ls -A /sys/class/ublk-char) ]]; then rc=1
    elif [[ -n $member ]]; then
        if [[ $(losetup -n -O BACK-FILE "$member") == "$work/member.img" ]]; then
            losetup -d "$member" || rc=1
        else rc=1; fi
    fi
    if mountpoint -q "$backing"; then umount "$backing" || rc=1; fi
    if ((rc == 0)); then rm -- member.img backing.img || rc=1; fi
    echo "CASE-EXIT=$rc"; exit "$rc"
}
trap cleanup EXIT; trap 'exit 143' TERM
mkdir "$backing"
truncate -s 256M backing.img
mkfs.ext4 -q -F -O verity backing.img
mount -o loop backing.img "$backing"
mkdir "$backing/packs"
fallocate -l 768M member.img
member=$(losetup --find --show "$work/member.img"); udevadm settle --timeout=10
pool="packout${work##*.}"; target="$pool/vol"
ctl() { timeout --kill-after=4s 25s "$cli" "$@"; }
packs() { ctl block local-packs "$target" "$@"; }
pack_attempt() {
    local output=$1 error=$2 rc=0
    shift 2
    # Kernel probe I/O can hold the Pool lock briefly during attachment.
    # Retry only this explicit refusal before the operation starts.
    for ((attempt=0;attempt<40;attempt++)); do
        rc=0; packs "$@" >"$output" 2>"$error" || rc=$?
        if ((rc != 1)) || ! {
            grep -Fq 'live Pool owner busy or unavailable; inspect before retrying' "$error" ||
            { [[ -f $output ]] && grep -Fq 'live Pool owner busy or unavailable; inspect before retrying' "$output"; }
        }; then
            return "$rc"
        fi
        sleep .1
    done
    return "$rc"
}
# Initializing the entire disposable member can take longer than a live
# control operation on a busy QA host. Do not retry a timed-out create.
timeout --kill-after=4s 90s "$cli" pool create --no-mount --zero "$pool" --devices "$member" --json >create.json
ctl volume create "$target" --size 67108864 --devices "$member"
: >attach.log
"$cli" block attach "$target" --devices "$member" --queue-depth 8 --drain-deadline-secs 5 >attach.log 2>&1 & owner=$!
for ((i=0;i<350;i++)); do
    kill -0 "$owner" || { cat attach.log; exit 1; }
    dev=$(sed -nE 's@^tidefs ublk carrier: serving (/dev/ublkb[0-9]+)$@\1@p' attach.log)
    [[ -b $dev ]] && break
    sleep .1
done
test -b "$dev"; test "$(readlink "/proc/$owner/exe")" = "$cli"
diskseq=$(cat "/sys/block/${dev##*/}/diskseq")
pack_attempt before.json before.err --json status || { cat before.json before.err; exit 1; }
instance=$(python3 -c 'import json; d=json.load(open("before.json")); assert d["directory"] is None; print(d["instance"])')
[[ $instance =~ ^[0-9a-f]{32}$ ]]

# Collect both mutations before checking their CLI exits: the old CLI panics
# after the owner has selected the directory and moved the allocation.
status_rc=0; pack_attempt /dev/full status.err status || status_rc=$?
configure_rc=0; pack_attempt /dev/full configure.err configure "$backing/packs" --instance "$instance" || configure_rc=$?
pack_attempt configured.json configured.err --json status || { cat configured.json configured.err; exit 1; }
python3 - "$backing/packs" "$instance" <<'PY'
import json, sys
d = json.load(open('configured.json'))
assert d['directory'] == sys.argv[1] and d['instance'] == sys.argv[2], d
assert d['publication_requires_reopen'] is False, d
open('expected', 'wb').write(b'\x63' * 65536)
PY
dd if=expected of="$dev" bs=65536 seek=16 oflag=direct conv=fsync,notrunc status=none
move_rc=0; pack_attempt /dev/full move.err move 1 --instance "$instance" --json || move_rc=$?
refused_rc=0; packs --json move 1 --instance 00000000000000000000000000000000 >/dev/full 2>refused.err || refused_rc=$?
ordinary_refused_rc=0
packs --json move 1 --instance 00000000000000000000000000000000 >refused.json || ordinary_refused_rc=$?
test "$ordinary_refused_rc" = 1
python3 -c 'import json; d=json.load(open("refused.json")); assert d["ok"] is False and "stale attachment instance" in d["error"], d'
mapfile -t selected < <(find "$backing/packs/.selected" -maxdepth 1 -type f -print)
test "${#selected[@]}" = 1
cmp expected "${selected[0]}"
dd if="$dev" bs=65536 skip=16 count=1 iflag=direct status=none | cmp expected -
test "$(cat "/sys/block/${dev##*/}/diskseq")" = "$diskseq"
ctl pool export "$pool"
wait "$owner"; owner=
test ! -e "/sys/block/${dev##*/}"
printf 'STATUS=%s CONFIGURE=%s MOVE=%s REFUSED=%s\n' "$status_rc" "$configure_rc" "$move_rc" "$refused_rc"
cat status.err configure.err move.err refused.err
[[ $status_rc == 1 && $configure_rc == 1 && $move_rc == 1 && $refused_rc == 1 ]]
grep -q 'failed to write live status text report to stdout' status.err
! grep -Eq 'owner reported|Attachment instance' status.err
grep -q 'failed to write live configure text report to stdout' configure.err
grep -Fq "$backing/packs" configure.err; grep -Fq "$instance" configure.err
grep -q 'failed to write live move JSON report to stdout' move.err
grep -Fq "$instance" move.err; grep -q '"moved": true' move.err
grep -q '"publication_requires_reopen": false' move.err
grep -q 'inspect status before retrying' move.err
grep -q 'stale attachment instance' refused.err
! grep -Eq 'owner reported|panicked' refused.err
! grep -q 'panicked' status.err configure.err move.err
echo LOCAL-PACK-OUTPUT-PASS
