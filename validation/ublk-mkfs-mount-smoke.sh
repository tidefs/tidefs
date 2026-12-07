#!/bin/sh
# Only the daemon selects the format target, from its fresh-device receipt.
set -eu
if [ "${TIDEFS_TEST_ISOLATED_UBLK:-}" != 1 ]; then
    echo 'verdict=skip (requires an explicitly isolated Linux guest)'; exit 77
fi
name=tidefs-block-volume-adapter-daemon
limit=${TIDEFS_UBLK_CMD_TIMEOUT:-300s}
mode=${TIDEFS_BINARY_MODE:-cargo}
case "$mode" in
    installed) command -v "$name" >/dev/null ;;
    cargo) timeout "$limit" cargo build --locked -p "$name" --features ublk-host ;;
    *) echo "invalid binary mode: $mode" >&2; exit 1 ;;
esac
for tool in mke2fs e2fsck; do
    command -v "$tool" >/dev/null || { echo "verdict=skip (missing $tool)"; exit 77; }
done
parent=${TIDEFS_VALIDATION_DIR:-${TMPDIR:-/tmp}}
mkdir -p "$parent"
dir=$(mktemp -d "$parent/ext4-smoke.XXXXXX")
echo "validation_dir=$dir"
report() {
    out=$dir/$2
    if [ "$mode" = cargo ]; then set -- cargo run --locked -p "$name" --features ublk-host -- "$1"; else set -- "$name" "$1"; fi
    if timeout "$limit" "$@" >"$out" 2>&1; then cat "$out"; else cat "$out" >&2; echo verdict=fail; exit 1; fi
}
field() {
    awk -F= -v key="$1" '$1==key {n++; v=$2; if(NF!=2) bad=1} END{if(n!=1 || bad || v=="")exit 1; print v}' "$dir/$2"
}
report ublk-control-open-preflight preflight.txt
admission=$(field control.admission_class preflight.txt)
reason=$(field control.refusal_class preflight.txt)
case "$admission:$reason" in
    Admitted:None|Degraded:None) ;;
    Refused:KernelBelowLinux700|Refused:MissingUblkControl) echo "verdict=skip ($reason)"; exit 77 ;;
    *) echo "verdict=fail ($admission: $reason)"; exit 1 ;;
esac
report ublk-ext4-smoke ext4-smoke.txt
if [ "$(field ext4.reopen_verified ext4-smoke.txt)" = true ]; then echo verdict=pass; else echo verdict=fail; exit 1; fi
