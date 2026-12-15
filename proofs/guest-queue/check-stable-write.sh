#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
mkdir "$work/root" "$work/guest" "$work/mount"
cp "$here/../mount-admission/MountLabelActivation.v" "$work/mount/"
cp "$here/../local-root/RootPublication.v" "$work/root/"
for unit in QueueLifetime Completion ReadOnlyBlock StableWrite SectorWindow CardPeer WriterReservation PortReservation; do cp "$here/$unit.v" "$work/guest/"; done
cd "$work"; set -- -q -Q root TideRoot -Q guest TideGuest -Q mount TideMount
rocq compile "$@" root/RootPublication.v
rocq compile "$@" mount/MountLabelActivation.v
for unit in QueueLifetime Completion ReadOnlyBlock StableWrite SectorWindow CardPeer WriterReservation PortReservation; do rocq compile "$@" "guest/$unit.v"; done
rocq check -silent -Q root TideRoot -Q guest TideGuest -Q mount TideMount TideGuest.StableWrite TideGuest.SectorWindow TideGuest.CardPeer TideGuest.WriterReservation TideGuest.PortReservation
cat > guest/Audit.v <<'END'
From Stdlib Require Import Strings.String.
From TideGuest Require Import StableWrite SectorWindow CardPeer WriterReservation PortReservation.
Open Scope string_scope.
Set Printing Width 2000.
Redirect "stable_reply" Eval vm_compute in StableWrite.stable_reply.
Redirect "write_address" Eval vm_compute in StableWrite.address_check.
Print Assumptions no_foreign_effect.
Print Assumptions identical_retry.
Print Assumptions dispatch_installs_answer.
Print Assumptions dispatch_once.
Print Assumptions no_old_dispatch.
Print Assumptions failed_dispatch_terminal.
Print Assumptions file_successor_floor.
Print Assumptions old_file_copy_refused.
Print Assumptions successor_requires_return.
Print Assumptions Handoff.grant_is_durable.
Print Assumptions Handoff.unfinished_refuses.
Print Assumptions FileRemount.remount_requires_drained_fresh_init.
Print Assumptions FileRemount.previous_destroy_cannot_return_remounted_attachment.
Print Assumptions FileRemount.first_accepted_fragment_requires_destroy.
Print Assumptions FileRemount.file_return_requires_platform_drain.
Print Assumptions Handoff.restarted_grant.
Print Assumptions Handoff.recovered_grant.
Print Assumptions Handoff.fenced_retirement_stays_busy.
Print Assumptions HostPorts.tap_owners_require_exact_pair.
Print Assumptions HostPacket.packet_requires_exact_binding.
Print Assumptions PacketBootstrap.launch_after_capability_drop.
Print Assumptions PairedPool.paired_grants_require_both.
Print Assumptions PairedPool.paired_return_requires_both.
Print Assumptions PairedPool.paired_recovery_requires_exact_approval.
Print Assumptions PairedPool.paired_readonly_block_unchanged.
Print Assumptions PairedPool.paired_file_readonly_does_not_grant_replay_or_block_volume.
Print Assumptions PairedPool.paired_fence_stops_both.
Print Assumptions Board.cold_release.
Print Assumptions Board.paired_replacement_requires_both.
Print Assumptions Board.lost_pair_reply_keeps_exclusion.
Print Assumptions Board.isolated_release.
Print Assumptions FileAccess.restricted_file_grant.
Print Assumptions SnapshotAccess.snapshot_grant.
Print Assumptions stale_before_bind.
Print Assumptions bound_selected.
Print Assumptions refused_port_drops.
Print Assumptions serves_only_after_both.
Print Assumptions refused_no_effect.
Print Assumptions bind_failure_no_takeover.
Print Assumptions failed_takeover_drops_only_reservation.
Print Assumptions served_exact.
Print Assumptions write_exact.
Print Assumptions covered_window.
Print Assumptions patch_exact.
Print Assumptions translated.
Print Assumptions observed_success_bound.
Print Assumptions lost_reply_can_hide_commit.
Print Assumptions error_can_hide_commit.
Print Assumptions lost_ring_cut_never_reenters.
END
rocq compile "$@" -output-directory . guest/Audit.v >audit.log
[ "$(grep -cx 'Closed under the global context' audit.log)" = 49 ]
for inc in write_address stable_reply; do
    sed -n 's/^ *=[[:space:]]*"\([^"\\]*\)"$/\1/p' "$inc.out" > "$inc.inc"
    cmp "$inc.inc" "$here/../../crates/tidefs-guest-volume/src/$inc.inc"
done
echo 'Checked writer reservation order, guest write addresses, status and acknowledged publication cuts.'
