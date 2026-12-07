#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Original two-row entry point.
set -eu
[ "$#" -eq 1 ] || { echo "usage: $0 /absolute/path/to/built-xfstests" >&2; exit 1; }
exec "$(dirname "$0")/run-mounted-rows.sh" "$1" generic/004 generic/002
