#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run M2 against one clean source revision in a disposable Linux test environment.
set -eu
if [ "$#" -ne 5 ]; then
    echo 'usage: check-m2.sh KOIKA_COQ_DIR KERNEL BUSYBOX UBLK_KO NEW_ARTIFACT_DIR' >&2
    exit 2
fi
koika=$(realpath -e -- "$1")
kernel=$(realpath -e -- "$2")
busybox=$(realpath -e -- "$3")
ublk=$(realpath -e -- "$4")
out=$(realpath -m -- "$5")
repo=$(cd "$(dirname "$0")/../.." && pwd -P)
case "$out/" in "$repo/"*) echo 'artifacts must be outside the checkout' >&2; exit 2;; esac
cd "$repo"
revision=$(git rev-parse HEAD)
check_source() {
    test "$(git rev-parse HEAD)" = "$revision" && test -z "$(git status --porcelain --untracked-files=all)" || {
        echo 'M2 requires an unchanged clean checkout' >&2
        exit 1
    }
}
check_source
test -f "$koika/CompilerCorrectness/Correctness.vo"
umask 077
mkdir -- "$out"
# Record the exit code in the guest even if the SSH client is disconnected.
trap 'result=$?; printf "%s\n" "$result" > "$out/result.tmp"; mv "$out/result.tmp" "$out/result"' EXIT
exec >"$out/run.log" 2>&1
verus=$(command -v "${VERUS:-verus}")
export VERUS="$(realpath -e -- "$verus")" CARGO_TARGET_DIR="$out/target"
{
    printf 'source: %s\n' "$revision"
    coqc --version
    ocamlopt -version
    rustc +1.88.0 --version
    RUSTUP_TOOLCHAIN=1.100.0 "$VERUS" --version
    sha256sum -- "$VERUS" "$koika/CompilerCorrectness/Correctness.vo" "$kernel" "$busybox" "$ublk"
} > "$out/inputs.txt"
grep -q '^The Coq Proof Assistant, version 8\.20\.1$' "$out/inputs.txt"
grep -q '^  Version: 0\.2026\.11\.29\.f823b28$' "$out/inputs.txt"
export RUSTUP_TOOLCHAIN=1.88.0
cargo build --offline --locked -p tidefsctl --features block-volume
python3 validation/power-cut/run.py "$CARGO_TARGET_DIR/debug/tidefsctl" "$kernel" "$busybox" "$ublk" "$out/media"
RUSTUP_TOOLCHAIN=1.100.0 python3 proofs/local-root/verify-rotation.py
python3 proofs/frame-join/check-producer.py
cargo run --offline --quiet --locked -p tidefs-canonical-frame --example circuit_vectors > "$out/FrameVectors.v"
gateware/frame/check.sh "$koika" "$out/FrameVectors.v"
check_source
(cd "$out"; sha256sum --check media/sha256.txt)
echo "M2 VM and correspondence checks passed for $revision"
