#!/bin/sh
# Verify an online grow of a disposable ublk device. Exit 77 means the
# required carrier was absent; a command failure or missing evidence is not a pass.
set -eu
name=tidefs-block-volume-adapter-daemon
mode=${TIDEFS_BINARY_MODE:-cargo}
limit=${TIDEFS_UBLK_CMD_TIMEOUT:-300s}
dir=${TIDEFS_VALIDATION_DIR:-/tmp/tidefs-ublk-resize-validation}
mkdir -p "$dir"
case "$mode" in
    installed) command -v "$name" >/dev/null ;;
    cargo) timeout "$limit" cargo build --locked -p "$name" --features ublk-host ;;
    *) echo "invalid binary mode: $mode" >&2; exit 1 ;;
esac
run() {
    if [ "$mode" = cargo ]; then set -- cargo run --locked -p "$name" --features ublk-host -- "$1"; else set -- "$name" "$1"; fi
    timeout "$limit" "$@"
}
report() {
    if run "$1" >"$dir/$2" 2>&1; then cat "$dir/$2"; else cat "$dir/$2" >&2; echo verdict=fail; exit 1; fi
}
field() {
    # Exact key, exactly one value. A partial or ambiguous report fails closed.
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
report resize-smoke resize-smoke.txt
if [ "$(field update_size.growth_verified resize-smoke.txt)" = true ]; then
    echo verdict=pass
else
    echo verdict=fail
    exit 1
fi
