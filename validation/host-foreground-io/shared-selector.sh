#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run with root in disposable Linux QA; args are arm, private provider and test binary.
set -eu
arm=$1 provider=$2 testbin=$3
shim=$(dirname "$0")/hold.c
d=$(mktemp -d /var/tmp/qa-shared-selector.XXXXXX)
pid=
cleanup() {
    if [ -n "$pid" ]; then
        kill "$pid" 2>/dev/null || :
        wait "$pid" 2>/dev/null || :
    fi
    rm -rf -- "$d"
}
trap cleanup EXIT
trap 'exit 124' TERM
mkdir -m 700 "$d/service"
mkfifo -m 600 "$d/release"
exec 8<>"$d/release"
cc -shared -fPIC -O2 -Wall -Wextra -Werror -o "$d/hold.so" "$shim" -ldl
case "$arm" in
    apply|drop) set -- TIDEFS_TEST_STALL_SELECTOR_COPY=1;;
    lose-first) set -- TIDEFS_TEST_STALL_SELECTOR_COPY=2 TIDEFS_TEST_LOSE_FIRST_SELECTOR=1;;
    *) exit 2;;
esac
env "$@" LD_PRELOAD="$d/hold.so" \
    TIDEFS_TEST_STALL_ARM="$d/armed" TIDEFS_TEST_STALL_MEMBER="$d/device.img" \
    TIDEFS_TEST_STALL_READY="$d/ready" TIDEFS_TEST_STALL_RELEASE="$d/release" \
    TIDEFS_TEST_STALL_WORKER=tidefs-write- TIDEFS_TEST_STALL_WRITE_TAG=not-used-for-this-fixture \
    "$provider" "$d/service" 2 2 &
pid=$!
for _ in $(seq 1 100); do
    [ -S "$d/service/read" ] && [ -S "$d/service/write" ] && break
    sleep .03
done
env QA_SHARED_SELECTOR="$d" QA_SELECTOR_RESULT="$arm" \
    "$testbin" --ignored --nocapture hosted_shared_checkpoint_retains_exact_typed_root
