#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Disposable same-host reference. No service units or host Ceph configuration.
set -euo pipefail
if [[ $# == 5 ]]; then
    [[ $3 == 2 && $4 == --owner-cache-zero-files && $5 == /* && -x $5 && ! $1 -ef $5 ]]
else
    [[ ( $# == 3 || ( $# == 4 && ( $4 == --chunk-widths || $4 == --warm-residency || $4 == --xattr-scan || $4 == --directory-listings || $4 == --writable-reopens || $4 == --writable-read-shapes || $4 == --owner-cache-workset-switch || $4 == --owner-cache-workset-switch-reverse || $4 == --owner-cache-workset-switch-pages || $4 == --owner-cache-workset-switch-pages-reverse || $4 == --owner-cache-workset-switch-reclaim || $4 == --owner-cache-workset-switch-reclaim-reverse || $4 == --owner-cache-workset-switch-memory-high || $4 == --owner-cache-workset-switch-memory-high-reverse || $4 == --owner-cache-scan || $4 == --owner-cache-overlap || $4 == --owner-cache-overlap-reverse || $4 == --owner-cache-ceph-budget || $4 == --owner-cache-ceph-budget-reverse || $4 == --owner-cache-ceph-budget-paced || $4 == --owner-cache-ceph-budget-paced-reverse || $4 == --owner-cache-warm-advice || $4 == --owner-cache-warm-advice-reverse || $4 == --fixed-warm-reopens || $4 == --held-warm-reopens || $4 == --held-warm-reopens-reverse || $4 == --mapped-cross-advice ) ) ) ]]
fi
[[ $(id -u) == 0 && $1 == /* && $2 == /* ]]
[[ $3 =~ ^[1-8]$ && -x $1 && -d $2 ]]
[[ $(readlink /proc/self/ns/net) != "$(readlink /proc/1/ns/net)" ]]
[[ $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
[[ $(ip -o link show | wc -l) == 1 ]]
ip link set lo up
[[ -z $(ip -o addr show scope global) ]]
umask 077
tidefs=$1
rounds=$3
probe=$(dirname "$(realpath "$0")")/fixed-ceph-reference.py
d=$(mktemp -d "$2/ceph-reference.XXXXXX")
echo "CephFS scratch (disposable): $d" >&2
export CEPH_CONF="$d/ceph.conf"
fsid=$(cat /proc/sys/kernel/random/uuid)
osd_uuid=$(cat /proc/sys/kernel/random/uuid)
printf '%s\n' "$fsid" > "$d/fsid"
mkdir "$d"/{mon,osd,mgr,mds}
pids=()
cleanup() {
    saved=$?
    trap - EXIT INT TERM
    # Stop clients and their servers before the daemons that they depend on.
    # The disposable MDS can still need the OSD and monitor during shutdown.
    for ((i=${#pids[@]}-1;i>=0;i--)); do
        pid=${pids[i]}
        kill "$pid" 2>/dev/null || :
        for ((attempt=0;attempt<100;attempt++)); do
            kill -0 "$pid" 2>/dev/null || break
            sleep .1
        done
        if kill -0 "$pid" 2>/dev/null; then
            echo "Ceph daemon $pid did not stop on SIGTERM" >&2
            kill -KILL "$pid" 2>/dev/null || :
            saved=1
        fi
        wait "$pid" || :
    done
    exit "$saved"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
cat >"$CEPH_CONF" <<EOF
[global]
fsid = $fsid
mon initial members = qa
mon host = [v2:127.0.0.1:3300/0,v1:127.0.0.1:6789/0]
public network = 127.0.0.0/8
cluster network = 127.0.0.0/8
ms_cluster_mode = secure
ms_service_mode = secure
ms_client_mode = secure
keyring = $d/admin.keyring
admin socket = $d/\$name.asok
pid file = $d/\$name.pid
log file = $d/\$name.log
osd pool default size = 1
osd pool default min size = 1
osd pool default pg num = 8
mon allow pool size one = true
[mon.qa]
mon data = $d/mon
[osd.0]
osd data = $d/osd
keyring = $d/osd/keyring
bluestore block size = 2147483648
bluestore block create = true
osd memory target = 1073741824
[mgr.qa]
mgr data = $d/mgr
keyring = $d/mgr/keyring
[mds.qa]
mds data = $d/mds
keyring = $d/mds/keyring
mds cache memory limit = 268435456
EOF
ceph-authtool --create-keyring "$d/monitor.keyring" --gen-key -n mon. --cap mon 'allow *' >/dev/null
ceph-authtool --create-keyring "$d/admin.keyring" --gen-key -n client.admin \
    --cap mon 'allow *' --cap osd 'allow *' --cap mds 'allow *' --cap mgr 'allow *' >/dev/null
ceph-authtool "$d/monitor.keyring" --import-keyring "$d/admin.keyring" >/dev/null
monmaptool --create --addv qa '[v2:127.0.0.1:3300/0,v1:127.0.0.1:6789/0]' --fsid "$fsid" "$d/monmap" >"$d/map.log" 2>&1
ceph-mon --mkfs -i qa --monmap "$d/monmap" --keyring "$d/monitor.keyring" >"$d/mon-mkfs.log" 2>&1
ceph-mon -f -i qa >"$d/mon-foreground.log" 2>&1 & pids+=("$!")
ctl() { timeout 12 ceph -n client.admin --keyring "$d/admin.keyring" "$@"; }
poll() {
    for _ in {1..30}; do
        if "$@"; then return; fi
        for pid in "${pids[@]}"; do kill -0 "$pid" || return 1; done
        sleep .5
    done
    echo "Ceph readiness check timed out: $*" >&2
    return 1
}
check_mon() { ctl fsid 2>/dev/null | grep -Fxq "$fsid"; }
poll check_mon
ctl auth get-or-create mgr.qa mon 'allow profile mgr' osd 'allow *' mds 'allow *' -o "$d/mgr/keyring"
ceph-mgr -f -i qa >"$d/mgr-foreground.log" 2>&1 & pids+=("$!")
[[ $(ctl osd new "$osd_uuid") == 0 ]]
ctl auth get-or-create osd.0 mon 'allow profile osd' mgr 'allow profile osd' osd 'allow *' -o "$d/osd/keyring"
[[ ! -e "$d/osd/block" && ! -L "$d/osd/block" ]]
ceph-osd --mkfs -i 0 --osd-uuid "$osd_uuid" >"$d/osd-mkfs.log" 2>&1
[[ -f "$d/osd/block" && ! -L "$d/osd/block" ]]
ctl osd crush add osd.0 0.002 root=default host=qa
ceph-osd -f -i 0 >"$d/osd-foreground.log" 2>&1 & pids+=("$!")
check_osd() { ctl osd tree --format json | python3 -c 'import json,sys; assert any(x.get("name")=="osd.0" and x.get("status")=="up" for x in json.load(sys.stdin)["nodes"])' 2>/dev/null; }
poll check_osd
ctl osd pool create qameta 8 --autoscale-mode=off
ctl osd pool create qadata 8 --autoscale-mode=off
ctl fs new qa qameta qadata
ctl auth get-or-create mds.qa mon 'allow profile mds' mgr 'allow profile mds' osd 'allow rwx' mds 'allow *' -o "$d/mds/keyring"
ceph-mds -f -i qa >"$d/mds-foreground.log" 2>&1 & pids+=("$!")
check_mds() {
    ctl fs status qa --format json | python3 -c 'import json,sys; assert any(x["rank"] == 0 and x["state"] == "active" for x in json.load(sys.stdin)["mdsmap"])' 2>/dev/null
}
check_pgs() { ctl pg dump pgs --format json 2>/dev/null | python3 -c 'import json, sys; p=json.load(sys.stdin)["pg_stats"]; assert len(p)>=16 and all(x["state"]=="active+clean" for x in p)' 2>/dev/null; }
poll check_mds || { ctl fs status qa --format json; exit 1; }
poll check_pgs || { ctl pg stat; exit 1; }
ctl fs authorize qa client.seed / rw -o "$d/seed.keyring"
ctl fs authorize qa client.bench / r -o "$d/bench.keyring"
ceph-authtool -n client.bench -p "$d/bench.keyring" > "$d/bench.secret"
if [[ ${4:-} == --writable-reopens || ${4:-} == --writable-read-shapes ]]; then
    ceph-authtool -n client.seed -p "$d/seed.keyring" > "$d/seed.secret"
    args=()
    if [[ $4 == --writable-read-shapes ]]; then args+=(--compare-read-shapes); fi
    python3 -B "${probe%/*}/writable-reopen-reference.py" "$tidefs" "$d" --rounds "$rounds" "${args[@]}"
elif [[ ${4:-} == --xattr-scan ]]; then
    python3 -B "${probe%/*}/xattr-scan-reference.py" "$tidefs" "$d" --rounds "$rounds"
elif [[ ${4:-} == --owner-cache-zero-files ]]; then
    python3 -B "${probe%/*}/../owner-cache-scan/zero_reference.py" "$tidefs" "$5" "$d"
elif [[ ${4:-} == --owner-cache-workset-switch* || ${4:-} == --owner-cache-scan || ${4:-} == --owner-cache-overlap* || ${4:-} == --owner-cache-ceph-budget* || ${4:-} == --owner-cache-warm-advice* ]]; then
    args=()
    if [[ $4 == --owner-cache-workset-switch* ]]; then args+=(--workset-switch); fi
    if [[ $4 == --owner-cache-workset-switch-pages* ]]; then args+=(--page-residency); fi
    if [[ $4 == --owner-cache-workset-switch-reclaim* ]]; then args+=(--reader-reclaim); fi
    if [[ $4 == --owner-cache-workset-switch-memory-high* ]]; then args+=(--reader-memory-high); fi
    if [[ $4 == --owner-cache-overlap* ]]; then args+=(--overlap); fi
    if [[ $4 == --owner-cache-ceph-budget* ]]; then args+=(--ceph-budget); fi
    if [[ $4 == --owner-cache-ceph-budget-paced* ]]; then args+=(--paced-process); fi
    if [[ $4 == --owner-cache-warm-advice* ]]; then args+=(--warm-page-advice); fi
    if [[ $4 == *-reverse ]]; then args+=(--reverse); fi
    python3 -B "${probe%/*}/../owner-cache-scan/rotated.py" "$tidefs" "$d" --rounds "$rounds" "${args[@]}"
elif [[ ${4:-} == --fixed-warm-reopens || ${4:-} == --held-warm-reopens* ]]; then
    args=()
    if [[ $4 == --held-warm-reopens* ]]; then args+=(--held); fi
    if [[ $4 == --held-warm-reopens-reverse ]]; then args+=(--reverse); fi
    python3 -B "${probe%/*}/../owner-cache-scan/fixed_cross_reopen.py" "$tidefs" "$d" --rounds "$rounds" "${args[@]}"
elif [[ ${4:-} == --mapped-cross-advice ]]; then
    python3 -B "${probe%/*}/../owner-cache-scan/mapped_cross_advice.py" "$tidefs" "$d" --rounds "$rounds"
elif [[ ${4:-} == --directory-listings ]]; then
    python3 -B "${probe%/*}/directory-reference.py" "$tidefs" "$d" --rounds "$rounds" --trace
else
    python3 -B "$probe" "$tidefs" "$d" --rounds "$rounds" "${@:4}"
fi
poll check_pgs
