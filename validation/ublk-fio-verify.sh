#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# In a disposable Linux guest, write the five fio reports to a new directory.
# Only the private server selects the disk. Existing report directories are refused.
set -euo pipefail
[[ $# == 0 ]] || { echo 'fio verification takes no arguments or device path' >&2; exit 2; }
[[ ${TIDEFS_TEST_ISOLATED_UBLK:-} == 1 ]] || { echo 'disposable guest required (TIDEFS_TEST_ISOLATED_UBLK=1)' >&2; exit 1; }
command -v fio >/dev/null || { echo 'missing fio' >&2; exit 1; }
daemon=tidefs-block-volume-adapter-daemon
case ${TIDEFS_BINARY_MODE:-cargo} in
    installed) exec "$daemon" ublk-fio-verify ;;
    cargo) root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
        exec cargo run --locked --manifest-path "$root/Cargo.toml" -p "$daemon" -- ublk-fio-verify ;;
    *) echo 'TIDEFS_BINARY_MODE must be installed or cargo' >&2; exit 2 ;;
esac
