#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run unprivileged on a disposable x86-64 KVM host. No host disks or NICs.
set -eu
boot=boot.py
mode=
quorum=
case ${1:-} in
    --quorum-file|--quorum-block)
        [ "$#" -ge 2 ] || exit 2
        boot=check_provision.py
        mode=$1
        quorum=$(realpath -e -- "$2")
        shift 2 ;;
    --tap) boot=tap.py; shift ;;
    --recovery) boot=recovery.py; shift ;;
    --snapshots) boot=snapshots.py; shift ;;
    --provision) boot=check_provision.py; shift ;;
    --provision-packet) boot=check_provision.py; mode=--provision-packet; shift ;;
    --open-ports) boot=check_provision.py; mode=--open-ports; shift ;;
    --shared-pool) boot=check_provision.py; mode=--shared-pool; shift ;;
    --block-space-refusal) boot=check_provision.py; mode=--block-space-refusal; shift ;;
    --recover-paired) boot=check_provision.py; mode=--recover-paired; shift ;;
    --paired-snapshots) boot=check_provision.py; mode=--paired-snapshots; shift ;;
    --file-sync-loss) boot=check_provision.py; mode=--file-sync-loss; shift ;;
    --paired-file-sync-loss) boot=check_provision.py; mode=--paired-file-sync-loss; shift ;;
    --bridge-loss) boot=check_provision.py; mode=--bridge-loss; shift ;;
    --provision-tap) boot=check_provision.py; mode=--provision-tap; shift ;;
    --replace-pair) boot=check_provision.py; mode=--replace-pair; shift ;;
    --replace) boot=check_provision.py; mode=--replace; shift ;;
    --mirrors) boot=check_provision.py; mode=--mirrors; shift ;;
    --rebuild-mirrors) boot=check_provision.py; mode=--rebuild-mirrors; shift ;;
    --shrink) boot=check_provision.py; mode=--shrink; shift ;;
    --grow) boot=check_provision.py; mode=--grow; shift ;;
    --discard) boot=check_provision.py; mode=--discard; shift ;;
    --zeroes) boot=check_provision.py; mode=--zeroes; shift ;;
    --file-allocation) boot=check_provision.py; mode=--file-allocation; shift ;;
    --rename-flags) boot=check_provision.py; mode=--rename-flags; shift ;;
    --sparse) boot=check_provision.py; mode=--sparse; shift ;;
esac
usage() {
    echo "usage: $0 [--quorum-file SPEC|--quorum-block SPEC|--tap|--recovery|--snapshots|--provision|--provision-tap|--provision-packet|--open-ports|--shared-pool|--block-space-refusal|--recover-paired|--paired-snapshots|--bridge-loss|--file-sync-loss|--paired-file-sync-loss|--replace|--replace-pair|--mirrors|--rebuild-mirrors|--shrink|--grow|--discard|--zeroes|--sparse|--rename-flags|--file-allocation] [--wide-ddr] [--profile PATH] VMLINUZ {builtin|VIRTIOFS.KO.ZST}" >&2
    exit 2
}
wide=
if [ "${1:-}" = --wide-ddr ]; then
    wide=--wide-ddr
    shift
fi
profile=
unset TIDEFS_TEST_SUME_LAUNCHER
if [ "${1:-}" = --profile ]; then
    [ "$#" = 4 ] || usage
    profile=$(realpath -e -- "$2")
    shift 2
    for program in tidefs-card-owner tidefs-sume-launch tidefs-sume-pci-preflight tidefsctl; do
        if ! [ -f "$profile/bin/$program" ] || ! [ -x "$profile/bin/$program" ]; then
            echo "profile needs an executable bin/$program" >&2
            exit 2
        fi
    done
    export TIDEFS_TEST_SUME_LAUNCHER="$profile/bin/tidefs-sume-launch"
fi
[ "$#" = 2 ] || usage
if [ "$mode" = --block-space-refusal ]; then
    [ -n "$profile" ] && [ -f "${TIDEFS_TEST_SPACE_POOL:-}" ] && [ -r "$TIDEFS_TEST_SPACE_POOL" ] || usage
    TIDEFS_TEST_SPACE_POOL=$(realpath -e -- "$TIDEFS_TEST_SPACE_POOL")
    export TIDEFS_TEST_SPACE_POOL
fi
if [ -n "$quorum" ] && [ -z "$profile" ]; then usage; fi
kernel=$(realpath "$1")
test -r "$kernel" || exit 2
module=
if [ "$2" != builtin ]; then
    module=$(realpath "$2")
    test -r "$module" || exit 2
fi
test "$(uname -m)" = x86_64 && test "$(id -u)" != 0 && test -w /dev/kvm || exit 2
if ! test -w /run/tidefs/import || ! test -w /run/tidefs/pools; then
    echo "prepare disposable writable /run/tidefs/{import,pools} directories" >&2
    exit 2
fi
busybox --list | grep -qx mke2fs
if [ -z "$profile" ]; then pkg-config --exists fuse3; fi
qemu-system-x86_64 --version | grep '^QEMU emulator version 8\.2\.'
qemu-system-x86_64 -device x-pci-proxy-dev,help | grep 'fd=<str>'
here=$(cd "$(dirname "$0")" && pwd -P)
cd "$here/../../.."
rtl=$PWD/gateware/frame/rtl
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-linux.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/root/bin" "$work/root/proc" "$work/root/dev" "$work/root/sys" "$work/root/mnt"
cp "$(command -v busybox)" "$work/root/bin/busybox"
cp "$here/init" "$work/root/init"
if [ "$mode" = --quorum-block ] && python3 -B -c '
import json, sys
with open(sys.argv[1]) as f:
    plan = json.load(f)
sys.exit(not (plan.get("filesystem") and not (plan.get("failover") or plan.get("cut_write"))))
' "$quorum"; then
    truncate -s 8M "$work/root/quorum.ext4"
    mkfs.ext4 -q -F -b 4096 -N 128 -m 0 -E nodiscard,lazy_itable_init=0,lazy_journal_init=0 "$work/root/quorum.ext4"
fi
if [ -n "$module" ]; then zstd -qd "$module" -o "$work/root/virtiofs.ko"; fi
cc -Wall -Werror -fsyntax-only proofs/virtiofs-guest-open-flags/check-x86.c
cc -static -Os -Wall -Werror -o "$work/root/bin/probe" "$here/probe.c"
if [ -n "$profile" ]; then
    install -m755 "$profile/bin/tidefs-sume-pci-preflight" "$work/root/bin/pci-preflight"
else
    cc -static -std=c11 -O2 -Wall -Wextra -Werror -o "$work/root/bin/pci-preflight" "$here/pci-preflight.c"
fi
(cd "$work/root" && find . -print0 | cpio -o -0 --quiet -H newc >../guest.cpio)
if [ -n "$profile" ]; then
    peer="$profile/bin/tidefs-card-owner"
    cli="$profile/bin/tidefsctl"
else
    export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/target}"
    cargo build --locked -p tidefs-card-peer --features named-pool --bin tidefs-card-owner
    cp "$CARGO_TARGET_DIR/debug/tidefs-card-owner" "$work/peer"
    cargo build --locked -p tidefsctl
    cp "$CARGO_TARGET_DIR/debug/tidefsctl" "$work/tidefsctl"
    peer="$work/peer"
    cli="$work/tidefsctl"
fi
python3 -B "$here/boot.py" --disconnect "$peer" "$cli"
python3 -B "$rtl/build.py" ddr_sim "$work/card.v" ${wide:+"$wide"}
cc -std=c11 -ffreestanding -Wall -Wextra -Werror -O2 -c \
    "$here/../firmware/card.c" -o "$work/management.o"
cc -std=c11 -ffreestanding -Wall -Wextra -Werror -O2 -c \
    "$here/../firmware/provision.c" -o "$work/provision.o"
verilator --cc --exe --build -j 3 --top-module tidefs_ddr_sim --Mdir "$work/obj" \
    -Wno-fatal -LDFLAGS "$work/management.o $work/provision.o" "$work/card.v" "$here/card.cpp" >"$work/build.log" 2>&1 || {
    tail -50 "$work/build.log" >&2
    exit 1
}
sed -n 's/^%Warning-\([^:]*\):.*/\1/p' "$work/build.log" | sort | uniq -c
"$work/obj/Vtidefs_ddr_sim" --contention </dev/null
python3 -B "$here/$boot" "$kernel" "$work/guest.cpio" "$work/obj/Vtidefs_ddr_sim" "$peer" "$cli" ${mode:+"$mode"} ${quorum:+"$quorum"}
