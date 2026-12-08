#!/usr/bin/env bash
# Disposable single-VM Ceph reference. No service units or caller-supplied devices.
set -euo pipefail
umask 077
if (( $# != 2 || EUID != 0 )); then
    echo 'Usage (root on a disposable Linux QA VM): run.sh NEW_OUTPUT_DIR EXACT_CONSUMER_C' >&2
    exit 2
fi
for cmd in ceph ceph-mon ceph-mgr ceph-osd ceph-authtool monmaptool rbd ip losetup modprobe python3 cc timeout fallocate blockdev; do
    command -v "$cmd" >/dev/null
done
mkdir -m 700 -- "$1"
out=$(cd -- "$1" && pwd -P)
# Keep Ceph's private Unix socket names well under Linux's path limit.
[[ $out != *[[:space:]]* && ${#out} -le 72 ]]
[[ $(df -B1 --output=avail "$out" | tail -1) -gt $((8 << 30)) ]]
[[ $(awk '/^MemAvailable:/{print $2}' /proc/meminfo) -gt $((9 << 20)) ]]
cc -std=c11 -O2 -Wall -Wextra -Werror -pthread "$2" -o "$out/consumer"
ns="rbd-reference-$$"
fsid=$(cat /proc/sys/kernel/random/uuid)
pids=() loops=() disk= namespace=0
in_ns() { ip netns exec "$ns" "$@"; }
ceph_cli() { in_ns timeout -k 3 20 ceph -c "$out/ceph.conf" -k "$out/admin.keyring" "$@"; }
rbd_admin() { in_ns timeout -k 3 30 rbd -c "$out/ceph.conf" -k "$out/admin.keyring" "$@"; }
rbd_client() { in_ns timeout -k 3 30 rbd -c "$out/ceph.conf" "$@"; }
owned_device() {
    local path=$1
    [[ -r $path/cluster_fsid && $(< "$path/cluster_fsid") == "$fsid" &&
        $(< "$path/pool") == reference && $(< "$path/name") == probe ]]
}
cleanup() {
    local rc=$? pid dev path
    trap - EXIT
    set +e
    # A timed-out map can still have installed a disk without printing its name.
    for path in /sys/bus/rbd/devices/[0-9]*; do
        if owned_device "$path"; then
            dev="/dev/rbd${path##*/}"
            rbd_client device unmap "$dev" --options noudev,force || {
                echo "unmap failed: $dev" >&2; rc=1;
            }
        fi
    done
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
    if (( namespace )); then ip netns del "$ns" || rc=1; fi
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
ip netns add "$ns"
namespace=1
in_ns ip link set lo up
for ip in 11 12 13 21 22 23; do in_ns ip addr add "192.0.2.$ip/24" dev lo; done
modprobe loop
modprobe rbd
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
osd memory target = 1073741824
[client.admin]
keyring = $out/admin.keyring
EOF
ceph-authtool --create-keyring "$out/mon.keyring" --gen-key -n mon. --cap mon 'allow *'
ceph-authtool --create-keyring "$out/admin.keyring" --gen-key -n client.admin \
    --cap mon 'allow *' --cap mgr 'allow *' --cap osd 'allow *'
ceph-authtool "$out/mon.keyring" --import-keyring "$out/admin.keyring"
monmaptool --create --fsid "$fsid" --addv a '[v2:192.0.2.11:3300]' \
    --addv b '[v2:192.0.2.12:3300]' --addv c '[v2:192.0.2.13:3300]' "$out/monmap"
for name in a b c; do
    mkdir "$out/mon-$name"
    in_ns timeout -k 2 15 ceph-mon -c "$out/ceph.conf" -i "$name" --mon-data "$out/mon-$name" --mkfs \
        --monmap "$out/monmap" --keyring "$out/mon.keyring"
    ip netns exec "$ns" ceph-mon -f -c "$out/ceph.conf" -i "$name" --mon-data "$out/mon-$name" \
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
ip netns exec "$ns" ceph-mgr -f -c "$out/ceph.conf" -i a --mgr-data "$out/mgr-a" --public-addr 192.0.2.11 \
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
    in_ns timeout -k 3 35 ceph-osd -c "$out/ceph.conf" -i "$id" --osd-data "$dir" --mkfs --osd-uuid "$uuid" \
        --keyring "$dir/keyring"
    ip netns exec "$ns" ceph-osd -f -c "$out/ceph.conf" -i "$id" --osd-data "$dir" --keyring "$dir/keyring" \
        >"$out/osd-$id.log" 2>&1 &
    pids+=("$!")
done
for _ in {1..30}; do
    if ceph_cli mgr stat --format json | python3 -c 'import json,sys; sys.exit(not json.load(sys.stdin)["available"])'; then break; fi
    sleep 1
done
ceph_cli osd pool create reference 8 8 replicated
ceph_cli osd pool get reference all --format json >"$out/pool.json"
rbd_admin pool init reference
rbd_admin create reference/probe --size 64M --image-feature layering
ceph_cli auth get-or-create client.probe mon 'profile rbd' osd 'profile rbd pool=reference' \
    mgr 'profile rbd pool=reference' -o "$out/writer.keyring"
ceph_cli auth get-or-create client.reader mon 'profile rbd' osd 'profile rbd-read-only pool=reference' \
    -o "$out/reader.keyring"
replicas_ready() {
    ceph_cli status --format json >"$out/status.json" && python3 - "$out/status.json" "$out/pool.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    status = json.load(f)
with open(sys.argv[2]) as f:
    pool = json.load(f)
osds, pgs = status['osdmap'], status['pgmap']
sys.exit(not (pool['size'] == 3 and pool['min_size'] == 2
              and osds['num_up_osds'] == osds['num_in_osds'] == 3
              and pgs['num_pgs'] > 0
              and pgs['pgs_by_state'] == [dict(state_name='active+clean', count=pgs['num_pgs'])]))
PY
}
for _ in {1..30}; do replicas_ready && break; sleep 1; done
replicas_ready
# Write exactly the three pseudorandom blocks used by the TideFS consumer.
python3 - "$out/pattern" <<'PY'
import sys
mask = (1 << 64) - 1
with open(sys.argv[1], 'xb') as f:
    for block in (2049, 2050, 2051):
        s = block ^ 0xefba9eb2872acd30
        page = bytearray()
        for _ in range(4096):
            s ^= (s << 13) & mask
            s ^= s >> 7
            s ^= (s << 17) & mask
            page.append(s & 255)
        f.write(page)
PY
map_image() {
    local mode=$1 id=$2 key=$3
    disk=$(rbd_client --id "$id" --keyring "$key" device map reference/probe \
        -o "noudev,ms_mode=secure,mount_timeout=12,osd_request_timeout=12,$mode")
    [[ $disk =~ ^/dev/rbd[0-9]+$ && -b $disk ]]
    owned_device "/sys/bus/rbd/devices/${disk#/dev/rbd}"
    [[ $(blockdev --getsize64 "$disk") == 67108864 ]]
}
map_image rw probe "$out/writer.keyring"
timeout -k 3 30 dd if="$out/pattern" of="$disk" bs=4096 seek=2049 oflag=direct conv=fsync,notrunc status=none
rbd_client device unmap "$disk" --options noudev
disk=
map_image ro reader "$out/reader.keyring"
[[ $(blockdev --getro "$disk") == 1 ]]
timeout -k 3 30 dd if="$disk" of="$out/readback" bs=4096 skip=2049 count=3 iflag=direct,fullblock status=none
cmp "$out/pattern" "$out/readback"
ceph_cli osd map reference "$(rbd_admin info reference/probe --format json | python3 -c 'import json,sys; print(json.load(sys.stdin)["block_name_prefix"] + ".0000000000000002")')" --format json >"$out/placement.json"
python3 - "$out/placement.json" <<'PY'
import json, sys
with open(sys.argv[1]) as f:
    acting = json.load(f)['acting']
assert len(set(acting)) == 3
print(f'Ceph placement acting={acting}')
PY
for arm in hot miss miss hot hot miss; do
    timeout -k 3 60 "$out/consumer" "time-$arm" "$disk" 3
done
rbd_client device unmap "$disk" --options noudev
disk=
printf 'PASS: three clean replicas, exact flushed image and exact direct RBD probes\n'
