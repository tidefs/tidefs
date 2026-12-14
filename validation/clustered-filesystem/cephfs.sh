#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Disposable single-VM CephFS reference. No services or caller-supplied disks.
set -euo pipefail
umask 077
if (( $# != 2 || EUID != 0 )); then
    echo 'Usage (root on a disposable Linux QA VM): cephfs.sh NEW_OUTPUT_DIR ABSOLUTE_CEPH_MDS' >&2
    exit 2
fi
[[ $(readlink /proc/self/ns/net) != "$(readlink /proc/1/ns/net)" ]]
[[ $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
for cmd in ceph ceph-mon ceph-mgr ceph-osd ceph-authtool monmaptool mount.ceph ip losetup modprobe python3 timeout fallocate findmnt; do
    command -v "$cmd" >/dev/null
done
mds=$2
[[ $mds == /* && -x $mds ]]
probe=$(cd -- "$(dirname -- "$0")" && pwd -P)/read_probe.py
mkdir -m 700 -- "$1"
out=$(cd -- "$1" && pwd -P)
[[ $out != *[[:space:]]* && ${#out} -le 72 ]]
[[ $(df -B1 --output=avail "$out" | tail -1) -gt $((8 << 30)) ]]
mkdir "$out/mount"
fsid=$(cat /proc/sys/kernel/random/uuid)
pids=() loops=()
ceph_cli() { timeout -k 3 20 ceph -c "$out/ceph.conf" -k "$out/admin.keyring" "$@"; }
cleanup() {
    local rc=$? pid dev
    trap - EXIT
    set +e
    if mountpoint -q "$out/mount"; then
        timeout -k 3 20 umount "$out/mount" || { rc=1; umount -l "$out/mount"; }
    fi
    for pid in "${pids[@]}"; do kill -TERM "$pid" 2>/dev/null; done
    for _ in {1..30}; do
        local alive=0
        for pid in "${pids[@]}"; do kill -0 "$pid" 2>/dev/null && alive=1; done
        ((alive)) || break
        sleep 0.2
    done
    for pid in "${pids[@]}"; do kill -KILL "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; done
    for dev in "${loops[@]}"; do losetup -d "$dev" || rc=1; done
    if losetup -a | grep -F "($out/"; then
        echo 'loop detach not complete' >&2; rc=1
    fi
    if ((rc == 0)); then
        # All three image names are ours and every loop is detached.
        for slot in 1 2 3; do rm -f -- "$out/osd-$slot.raw"; done
    fi
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
ip link set lo up
for ip in 11 12 13 21 22 23; do ip addr add "192.0.2.$ip/24" dev lo; done
modprobe loop
modprobe ceph
ceph --version
uname -r
cat > "$out/ceph.conf" <<EOF
[global]
fsid = $fsid
mon initial members = a,b,c
mon host = [v2:192.0.2.11:3300],[v2:192.0.2.12:3300],[v2:192.0.2.13:3300]
public network = 192.0.2.0/24
auth cluster required = cephx
auth service required = cephx
auth client required = cephx
auth allow insecure global id reclaim = false
ms bind ipv6 = false
ms bind msgr1 = false
ms cluster mode = secure
ms service mode = secure
ms client mode = secure
ms mon cluster mode = secure
ms mon service mode = secure
ms mon client mode = secure
admin socket = $out/\$name.asok
osd pool default size = 3
osd pool default min size = 2
osd pool default pg autoscale mode = off
osd memory target = 1073741824
[client.admin]
keyring = $out/admin.keyring
EOF
ceph-authtool --create-keyring "$out/mon.keyring" --gen-key -n mon. --cap mon 'allow *'
ceph-authtool --create-keyring "$out/admin.keyring" --gen-key -n client.admin \
    --cap mon 'allow *' --cap mgr 'allow *' --cap osd 'allow *' --cap mds 'allow *'
ceph-authtool "$out/mon.keyring" --import-keyring "$out/admin.keyring"
monmaptool --create --fsid "$fsid" --addv a '[v2:192.0.2.11:3300]' \
    --addv b '[v2:192.0.2.12:3300]' --addv c '[v2:192.0.2.13:3300]' "$out/monmap"
for name in a b c; do
    mkdir "$out/mon-$name"
    timeout -k 2 15 ceph-mon -c "$out/ceph.conf" -i "$name" --mon-data "$out/mon-$name" --mkfs \
        --monmap "$out/monmap" --keyring "$out/mon.keyring"
    ceph-mon -f -c "$out/ceph.conf" -i "$name" --mon-data "$out/mon-$name" \
        >"$out/mon-$name.log" 2>&1 &
    pids+=("$!")
done
quorum_ready() {
    ceph_cli quorum_status --format json >"$out/quorum.json" && python3 - "$out/quorum.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    sys.exit(sorted(json.load(f)['quorum_names']) != ['a', 'b', 'c'])
PY
}
for _ in {1..10}; do quorum_ready && break; sleep 1; done
quorum_ready
mkdir "$out/mgr-a"
ceph_cli auth get-or-create mgr.a mon 'allow profile mgr' osd 'allow *' mds 'allow *' -o "$out/mgr-a/keyring"
ceph-mgr -f -c "$out/ceph.conf" -i a --mgr-data "$out/mgr-a" --public-addr 192.0.2.11 \
    >"$out/mgr-a.log" 2>&1 &
pids+=("$!")
for slot in 1 2 3; do
    backing="$out/osd-$slot.raw"
    (set -C; : > "$backing")
    fallocate -l 2G "$backing"
    dev=$(losetup --find --show --nooverlap --direct-io=on "$backing")
    [[ $dev =~ ^/dev/loop[0-9]+$ && -b $dev ]]
    loops+=("$dev")
    [[ $(losetup -n -O BACK-FILE "$dev") == "$backing" ]]
    uuid=$(cat /proc/sys/kernel/random/uuid)
    secret=$(ceph-authtool --gen-print-key)
    id=$(printf '{"cephx_secret":"%s"}\n' "$secret" | ceph_cli -i - osd new "$uuid")
    [[ $id =~ ^[0-9]+$ ]]
    dir="$out/osd-$id"
    mkdir "$dir"
    printf '[osd.%s]\n\tkey = %s\n' "$id" "$secret" >"$dir/keyring"
    unset secret
    ln -s "$dev" "$dir/block"
    cat >> "$out/ceph.conf" <<EOF
[osd.$id]
public addr = 192.0.2.2$slot
cluster addr = 192.0.2.2$slot
crush location = root=default host=reference-$slot
EOF
    timeout -k 3 35 ceph-osd -c "$out/ceph.conf" -i "$id" --osd-data "$dir" --mkfs --osd-uuid "$uuid" \
        --keyring "$dir/keyring"
    ceph-osd -f -c "$out/ceph.conf" -i "$id" --osd-data "$dir" --keyring "$dir/keyring" \
        >"$out/osd-$id.log" 2>&1 &
    pids+=("$!")
done
for _ in {1..30}; do
    if ceph_cli mgr stat --format json | python3 -c 'import json,sys; sys.exit(not json.load(sys.stdin)["available"])'; then break; fi
    sleep 1
done
ceph_cli config set global osd_pool_default_pg_autoscale_mode off
ceph_cli osd pool create fs-meta 8 8 replicated --autoscale-mode=off
ceph_cli osd pool create fs-data 8 8 replicated --autoscale-mode=off
for pool in fs-meta fs-data; do
    ceph_cli osd pool get "$pool" all --format json > "$out/$pool.json"
done
ceph_cli fs new reference fs-meta fs-data
mkdir "$out/mds-a"
ceph_cli auth get-or-create mds.a mon 'allow profile mds' mgr 'allow profile mds' osd 'allow rwx' mds 'allow' -o "$out/mds-a/keyring"
"$mds" -f -c "$out/ceph.conf" -i a --mds-data "$out/mds-a" --public-addr 192.0.2.11 >"$out/mds-a.log" 2>&1 &
pids+=("$!")
ready() {
    ceph_cli status --format json >"$out/status.json" && python3 - "$out" <<'PYREADY'
import json, sys
from pathlib import Path
out = Path(sys.argv[1])
for name in ('fs-meta', 'fs-data'):
    pool = json.loads((out / (name + '.json')).read_text())
    assert (pool['size'], pool['min_size']) == (3, 2)
s = json.loads((out / 'status.json').read_text())
p = s['pgmap']
sys.exit(not (s['osdmap']['num_up_osds'] == s['osdmap']['num_in_osds'] == 3
              and any(rank['status'] == 'up:active' for rank in s['fsmap'].get('by_rank', []))
              and p['num_pgs'] > 0
              and p['pgs_by_state'] == [dict(state_name='active+clean', count=p['num_pgs'])]))
PYREADY
}
for _ in {1..35}; do ready && break; sleep 1; done
ready
ceph_cli fs authorize reference client.probe / rw >"$out/probe.keyring"
ceph-authtool "$out/probe.keyring" --print-key -n client.probe >"$out/probe.secret"
mount_fs() {
    timeout -k 3 45 mount -t ceph "probe@$fsid.reference=/" "$out/mount" \
        -o "mon_addr=192.0.2.11:3300/192.0.2.12:3300/192.0.2.13:3300,ms_mode=secure,mount_timeout=12,noatime,noshare,secretfile=$out/probe.secret"
    [[ $(findmnt -rn -M "$out/mount" -o FSTYPE) == ceph ]]
}
mount_fs
python3 "$probe" seed "$out/mount"
timeout 30 umount "$out/mount"
mount_fs
python3 "$probe" verify "$out/mount"
python3 "$probe" time "$out/mount"
timeout 30 umount "$out/mount"
mount_fs
python3 "$probe" verify "$out/mount"
timeout 30 umount "$out/mount"
ready
printf 'PASS: exact CephFS bytes and namespace; three clean replicas at start and finish\n'
