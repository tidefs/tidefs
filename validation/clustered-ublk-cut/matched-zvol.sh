#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
umask 077
if [[ $# != 4 || ! $2 =~ ^[a-f0-9]{64}$ || ! $3 =~ ^[a-f0-9]{40}$ ]]; then
    echo "Usage: $0 INSTALLED_CLI CLI_SHA256 SOURCE_REV NEW_OUTPUT_DIRECTORY" >&2
    exit 2
fi
here=$(cd -- "$(dirname -- "$0")" && pwd -P)
bin=$(realpath -- "$1")
out=$(realpath -m -- "$4")
[[ $EUID == 0 && $(uname -r) == 7.0.0-44-generic && -x $bin ]]
[[ $(sha256sum < "$bin" | cut -d' ' -f1) == "$2" ]]
modprobe ublk_drv
modprobe zfs
[[ -c /dev/ublk-control && -z $(ls -A /sys/class/ublk-char) ]]
[[ -d /run/tidefs/import && -x /lib/udev/zvol_id ]]
active_pools=$(zpool list -H -o name)
[[ -z $active_pools && -z $(find /sys/class/block -maxdepth 1 -name 'zd[0-9]*' -print) ]]
# Require the measured CPU assignment, not just a count of configured vCPUs.
for cpu in {0..5}; do taskset -c "$cpu" true; done
parent=$(dirname -- "$out")
[[ $(findmnt -rn -o FSTYPE -T "$parent") == ext4 ]]
[[ $(df -B1 --output=avail "$parent" | tail -1) -gt $((6 << 30)) ]]
[[ $(printf '%s' "$out/media/tide1/h/s" | wc -c) -lt 108 ]]
mkdir -m 700 -- "$out"
mkdir -m 700 -- "$out/certs" "$out/media"
cc -O3 -Wall -Wextra -Werror -o "$out/durable-block" "$here/durable-block.c"
python3 - "$here/run.py" "$out/certs" <<'PY_CERTS'
import runpy, sys
from pathlib import Path
runpy.run_path(sys.argv[1])['certificates'](Path(sys.argv[2]))
PY_CERTS
printf 'source %s\n' "$3"
sha256sum "$bin" "$out/durable-block" "$here/durable-block.c" "$here/run.py" "$here/matched-zvol.sh"
findmnt -rn -o SOURCE,FSTYPE,OPTIONS -T "$out/media"
zfs version
uname -r
pool=tidefs_matched_$(printf "%s" "$out" | sha256sum | cut -c1-12)
pids=()
pool_live=0
stop_children() {
    local pid
    for pid in "${pids[@]}"; do kill -TERM "$pid" 2>/dev/null || true; done
    for pid in "${pids[@]}"; do wait "$pid" 2>/dev/null || true; done
    pids=()
}
clean() {
    local rc=$?
    trap - EXIT
    stop_children
    if [[ $pool_live == 1 ]]; then zpool export "$pool" || exit 1; fi
    if (( rc != 0 )) || [[ -n $(ls -A /sys/class/ublk-char) ]]; then
        echo "Comparison failed; retain private test state at $out" >&2
        exit 1
    fi
    du -sm "$out/media"
    rm -rf -- "$out/media" "$out/certs"
    df -h "$out"
    exit "$rc"
}
trap clean EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
ready() {
    local i
    for ((i=0;i<600;i++)); do
        grep -q "$2" "$1" && return
        kill -0 "$3" || { cat "$1"; return 1; }
        sleep .05
    done
    cat "$1"
    return 1
}
measure_zfs() {
    local run=$1 disk='' found i
    local dir=$out/$run media=$out/media/$run
    mkdir "$dir" "$media"
    truncate -s 768M "$media"/vdev{1,2,3}
    zpool create -d -o cachefile=none -o ashift=12 -O mountpoint=none -O compression=off -O checksum=on "$pool" mirror "$media"/vdev{1,2,3}
    pool_live=1
    zfs create -b 4096 -o sync=standard -V 67108864 "$pool/bench"
    for i in {1..100}; do
        found=$(find /sys/class/block -maxdepth 1 -regextype posix-extended -regex '.*/zd[0-9]+' -printf '%f\n')
        if [[ $found =~ ^zd[0-9]+$ && -b /dev/$found ]] && [[ $(/lib/udev/zvol_id "/dev/$found") == "$pool/bench" ]]; then disk=/dev/$found; break; fi
        sleep .05
    done
    [[ -n $disk ]]
    zpool status -P "$pool" > "$dir/status"
    zfs get -Hp -o property,value volsize,volblocksize,readonly,compression,checksum,sync,primarycache "$pool/bench" >"$dir/properties"
    timeout 900 taskset -c 4 "$out/durable-block" "$disk" | tee "$dir/stats"
    zpool export "$pool"
    pool_live=0
    du -sm "$media"
    rm -rf -- "$media"
}
measure_tide() {
    local run=$1 target n writer disk found genesis guid dataset i
    local dir=$out/$run media=$out/media/$run creds=$out/certs
    local holder=11111111111111111111111111111111
    mkdir "$dir" "$media" "$media/seed" "$media/h"
    truncate -s 768M "$media/seed/seed.img"
    "$bin" pool create tidecutseed --no-mount --file-devices --devices "$media/seed/seed.img" > "$dir/seed.log"
    "$bin" volume create tidecutseed/test --size 67108864 --devices "$media/seed/seed.img" >> "$dir/seed.log"
    "$bin" cluster volume-seed tidecutseed/test --devices "$media/seed/seed.img" > "$dir/seed.json"
    read -r guid dataset genesis < <(python3 - "$dir/seed.json" <<'JSON'
import json, sys
with open(sys.argv[1]) as f:
    record = json.load(f)
assert record['volume_bytes'] == 64 << 20
print(record['pool_id'], record['dataset_id'], record['root'])
JSON
    )
    [[ $guid =~ ^[a-f0-9]{32}$ && $dataset =~ ^[a-f0-9]{32}$ && $genesis =~ ^[a-f0-9]{64}$ ]]
    "$bin" cluster volume-create-deployment "$dir/deployment" --volume test \
        --seed-report "$dir/seed.json" --ca "$creds/ca.der" \
        --voter 1 127.0.0.1:38211 v1 "$creds/v1.der" 127.0.0.1:38212 s1 "$creds/s1.der" \
        --voter 2 127.0.0.2:38211 v2 "$creds/v2.der" 127.0.0.2:38212 s2 "$creds/s2.der" \
        --voter 3 127.0.0.3:38211 v3 "$creds/v3.der" 127.0.0.3:38212 s3 "$creds/s3.der" \
        --writer "$holder" "$creds/w1.der"
    for n in 2 3 1; do
        mkdir "$media/v$n" "$media/v$n/import"
        cp --sparse=always "$media/seed/seed.img" "$media/v$n/member"
        unshare -m --propagation private /bin/sh -c 'mount --bind "$1" /run/tidefs/import || exit; shift; exec "$@"' sh "$media/v$n/import" \
            taskset -c "$((n-1))" "$bin" cluster volume-voter --create --slot "$n" --state-dir "$media/v$n/state" \
            --deployment "$dir/deployment/deployment.toml" --devices "$media/v$n/member" \
            --private-key "$creds/v$n.key" --holder-service-key "$creds/s$n.key" \
            >"$dir/voter$n.log" 2>&1 &
        pids+=("$!")
        ready "$dir/voter$n.log" 'holder service on' "$!"
    done
    for i in {1..300}; do
        grep -q 'confirmed a fresh majority' "$dir"/voter{1,2,3}.log && break
        sleep .1
    done
    grep -q 'confirmed a fresh majority' "$dir"/voter{1,2,3}.log
    rm -- "$media/seed/seed.img"
    taskset -c 3,5 "$bin" block attach-writer --deployment "$dir/deployment/deployment.toml" --holder "$holder" \
        --private-key "$creds/w1.key" --state-dir "$media/h" --socket "$media/h/s" >"$dir/writer.log" 2>&1 &
    writer=$!
    pids+=("$writer")
    ready "$dir/writer.log" 'managed block endpoint serving' "$writer"
    found=$(find /sys/class/block -maxdepth 1 -regextype posix-extended -regex '.*/ublkb[0-9]+' -printf '%f\n')
    [[ $found =~ ^ublkb[0-9]+$ && -b /dev/$found && -S $media/h/s ]]
    disk=/dev/$found
    timeout 900 taskset -c 4 "$out/durable-block" "$disk" | tee "$dir/stats"
    kill -TERM "$writer"
    unset 'pids[3]'
    wait "$writer"
    grep -q 'writer grant returned at committed index' "$dir/writer.log"
    [[ ! -e $media/h/s && ! -e $disk && -z $(ls -A /sys/class/ublk-char) ]]
    stop_children
    du -sm "$media"
    rm -rf -- "$media"
}
for run in 1 2 3; do
    for fs in zfs tide; do
        echo "--- $fs$run"
        "measure_$fs" "$fs$run"
    done
done

python3 - "$out" <<'PY'
from pathlib import Path
from statistics import median
import sys

out = Path(sys.argv[1])
for path in ('zfs', 'tide'):
    trials = [dict(field.split('=') for field in (out / f'{path}{i}' / 'stats').read_text().split())
              for i in range(1, 4)]
    assert all(t['blocks'] == t['exact'] == '1024' for t in trials)
    throughput = median(float(t['MiB_s']) for t in trials)
    latency = median(float(t['p95_us']) for t in trials)
    print(f'{path} median: {throughput:.6f} MiB/s, p95 {latency / 1000:.3f} ms')
PY
