#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run unprivileged on a disposable x86-64 KVM host. No host disks or NICs.
set -eu
if [ "$#" != 2 ]; then
    echo "usage: $0 VMLINUZ VIRTIOFS.KO.ZST" >&2
    exit 2
fi
kernel=$(realpath "$1")
module=$(realpath "$2")
test -r "$kernel" && test -r "$module" || exit 2
test "$(uname -m)" = x86_64 && test "$(id -u)" != 0 && test -w /dev/kvm || exit 2
pkg-config --exists fuse3
qemu-system-x86_64 --version | grep '^QEMU emulator version 8\.2\.'
qemu-system-x86_64 -device x-pci-proxy-dev,help | grep 'fd=<str>'
here=$(cd "$(dirname "$0")" && pwd -P)
cd "$here/../../.."
rtl=$PWD/gateware/frame/rtl
work=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-linux.XXXXXX")
trap 'rm -rf "$work"' EXIT
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$work/target}"
mkdir -p "$work/root/bin" "$work/root/proc" "$work/root/dev" "$work/root/sys" "$work/root/mnt"
cp "$(command -v busybox)" "$work/root/bin/busybox"
cp "$here/init" "$work/root/init"
zstd -qd "$module" -o "$work/root/virtiofs.ko"
cc -Wall -Werror -fsyntax-only proofs/virtiofs-guest-open-flags/check-x86.c
cc -static -Os -Wall -Werror -o "$work/root/bin/probe" "$here/probe.c"
(cd "$work/root" && find . -print0 | cpio -o -0 --quiet -H newc >../guest.cpio)
cargo build --locked -p tidefs-frame-rtl-replay --example rtl_join --features named-pool
# The Join fault replay builds the same example without named-pool.
# Keep the tested executable even if that build runs during Verilation.
cp "$CARGO_TARGET_DIR/debug/examples/rtl_join" "$work/peer"
if printf 'mount 1\n' | timeout 120 "$work/peer" --linux >"$work/disconnect" 2>&1; then
    echo 'peer accepted disconnect during a live mount' >&2
    exit 1
fi
if ! grep -q '^mounted ' "$work/disconnect" ||
   ! grep -q 'card disconnected before handback' "$work/disconnect"; then
    cat "$work/disconnect" >&2
    exit 1
fi
echo 'PASSED disconnect refused before handback'
python3 -B "$rtl/build.py" ddr_sim "$work/card.v"
verilator --cc --exe --build -j 3 --top-module tidefs_ddr_sim --Mdir "$work/obj" \
    -Wno-fatal "$work/card.v" "$here/card.cpp" >"$work/build.log" 2>&1 || {
    tail -50 "$work/build.log" >&2
    exit 1
}
sed -n 's/^%Warning-\([^:]*\):.*/\1/p' "$work/build.log" | sort | uniq -c
"$work/obj/Vtidefs_ddr_sim" --contention </dev/null
python3 -B "$here/boot.py" "$kernel" "$work/guest.cpio" "$work/obj/Vtidefs_ddr_sim" "$work/peer"
