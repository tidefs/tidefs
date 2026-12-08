#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
cp "$here"/*.v "$work/"; cd "$work"
rocq compile -q -Q . TideGuest QueueLifetime.v
rocq compile -q -Q . TideGuest QueueCases.v
rocq compile -q -Q . TideGuest TicketGuard.v
rocq compile -q -Q . TideGuest RegisterStep.v
rocq compile -q -Q . TideGuest Completion.v
rocq compile -q -Q . TideGuest Descriptor.v
rocq compile -q -Q . TideGuest ClusterWriter.v
rocq check -silent -Q . TideGuest TideGuest.QueueLifetime TideGuest.QueueCases TideGuest.TicketGuard TideGuest.RegisterStep TideGuest.Completion TideGuest.Descriptor TideGuest.ClusterWriter
cat >Audit.v <<'END'
From TideGuest Require Import QueueLifetime QueueCases TicketGuard RegisterStep Completion Descriptor ClusterWriter.
Print Assumptions dispatch_exact.
Print Assumptions calls_refine.
Print Assumptions publish_iff_success.
Print Assumptions attempts_prefix_no_retry.
Print Assumptions release_requires_prior_stores.
Print Assumptions reusable_only_after_retire.
Print Assumptions completed_retires_once.
Print Assumptions ack_requires_idle.
Print Assumptions failed_cut_is_terminal.
Print Assumptions guard_exact.
Print Assumptions guard_returns_only_settled.
Print Assumptions walk_path.
Print Assumptions grant_write.
Print Assumptions destinations_authorized.
Print Assumptions rows_exact.
Print Assumptions response_writes_only_grants.
Print Assumptions collect_grants.
Print Assumptions walked_response_authorized.

Print Assumptions ClusterWriter.no_successor_without_fence.
Print Assumptions ClusterWriter.fault_retains_pin.
Print Assumptions ClusterWriter.flush_requires_settled.
Print Assumptions guard_touch.
Print Assumptions guard_finish.
Print Assumptions eval_exact.
Print Assumptions replay_exact.
Print Assumptions reachable_bounded.
Print Assumptions drain_pins_until_finish.
Print Assumptions ack_excludes_old_effect.
Print Assumptions finish_excludes_duplicate.
END
rocq compile -q -Q . TideGuest Audit.v >audit.log
cat audit.log
[ "$(grep -cx 'Closed under the global context' audit.log)" = 29 ]
