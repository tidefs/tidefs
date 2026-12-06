#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
mkdir "$work/root" "$work/guest"
cp "$here/../local-root/RootPublication.v" "$work/root/"
for unit in QueueLifetime Completion ReadOnlyBlock StableWrite; do cp "$here/$unit.v" "$work/guest/"; done
cd "$work"; set -- -q -Q root TideRoot -Q guest TideGuest
rocq compile "$@" root/RootPublication.v
for unit in QueueLifetime Completion ReadOnlyBlock StableWrite; do rocq compile "$@" "guest/$unit.v"; done
rocq check -silent -Q root TideRoot -Q guest TideGuest TideGuest.StableWrite
cat > guest/Audit.v <<'END'
From Stdlib Require Import Strings.String.
From TideGuest Require Import StableWrite.
Open Scope string_scope.
Set Printing Width 2000.
Redirect "stable_reply" Eval vm_compute in StableWrite.stable_reply.
Redirect "write_address" Eval vm_compute in StableWrite.address_check.
Print Assumptions write_exact.
Print Assumptions translated.
Print Assumptions observed_success_bound.
Print Assumptions lost_reply_can_hide_commit.
Print Assumptions error_can_hide_commit.
Print Assumptions lost_ring_cut_never_reenters.
END
rocq compile "$@" -output-directory . guest/Audit.v >audit.log
[ "$(grep -cx 'Closed under the global context' audit.log)" = 6 ]
for inc in write_address stable_reply; do
    sed -n 's/^ *=[[:space:]]*"\([^"\\]*\)"$/\1/p' "$inc.out" > "$inc.inc"
    cmp "$inc.inc" "$here/../../crates/tidefs-guest-volume/src/$inc.inc"
done
echo 'Checked guest write addresses, status and acknowledged publication cuts.'
