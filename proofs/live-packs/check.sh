#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
out=$(mktemp -d); trap 'rm -rf "$out"' EXIT
cp "$here"/RawAdmission.v "$here"/PackLayout.v "$here"/PackRetire.v "$here"/MirrorCheck.v "$here"/MirrorRetry.v "$here"/PackPoll.v "$here"/PackStartup.v "$here"/RemoteRead.v "$here"/SlotReuse.v "$here"/SlotResume.v "$here"/JobInstance.v "$here"/SnapshotCapture.v "$here"/ExternalRead.v "$here"/PackReceiptOwner.v "$here"/AuthorityPlacement.v "$here"/NativePackImage.v "$here"/NativeReplicaMove.v "$out/"
cd "$out"
for unit in RawAdmission PackLayout PackRetire MirrorCheck MirrorRetry PackPoll PackStartup RemoteRead SlotReuse SlotResume JobInstance SnapshotCapture ExternalRead PackReceiptOwner AuthorityPlacement NativePackImage NativeReplicaMove; do rocq compile -q -output-directory . "$unit.v"; done
rocq check -silent RawAdmission PackLayout PackRetire MirrorCheck MirrorRetry PackPoll PackStartup RemoteRead SlotReuse SlotResume JobInstance SnapshotCapture ExternalRead PackReceiptOwner AuthorityPlacement NativePackImage NativeReplicaMove
check() {
  { printf '%s\n' '// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note';
    sed -n 's/^ *=[[:space:]]*"\([^"\\]*\)"$/\1/p' "$1.out"; } > guard.in
  test "$(wc -l < guard.in)" -eq 2
  cmp guard.in "$here/../../$2"
}
check raw_veto_guard crates/tidefs-block-kmod/src/raw_veto.in
check pack_cut_guard crates/tidefs-local-member/src/pack_cut.in
check pack_unlink_guard crates/tidefs-local-member/src/pack_unlink.in
check pack_custody_admit crates/tidefs-local-member/src/pack_custody_admit.in
check pack_node_custody_fits crates/tidefs-local-member/src/pack_node_custody_fits.in
check mirror_continue_guard crates/tidefs-local-member/src/mirror_continue.in
check mirror_get_guard crates/tidefs-local-member/src/mirror_get.in
check retry_dispatch crates/tidefs-local-member/src/mirror_retry.in
check retry_settle crates/tidefs-local-member/src/mirror_settle.in
check read_cut_guard crates/tidefs-local-member/src/remote_read_cut.in
check read_get_guard crates/tidefs-local-member/src/remote_read_get.in
check slot_guard crates/tidefs-local-member/src/eligible.in
check slot_resume crates/tidefs-local-member/src/slot_resume.in
check slot_install crates/tidefs-local-member/src/slot_install.in
check pack_metadata_grant crates/tidefs-local-member/src/pack_metadata_grant.in
check instance_guard apps/tidefsctl/src/commands/job_instance.in
check job_fence crates/tidefs-local-member/src/job_fence.in
check snapshot_capture crates/tidefs-local-member/src/snapshot_capture.in
check existing_capture crates/tidefs-local-member/src/existing_capture.in
check new_capture crates/tidefs-local-member/src/new_capture.in
check capture_instance apps/tidefsctl/src/commands/capture_instance.in
check capture_generation crates/tidefs-local-member/src/capture_generation.in
check pressure_cause crates/tidefs-local-member/src/pressure_cause.in
check pack_capacity_cut crates/tidefs-local-member/src/pack_capacity_cut.in
check external_read crates/tidefs-local-member/src/external_read.in
check pack_takeover crates/tidefs-local-member/src/pack_takeover.in
check authority_publish crates/tidefs-local-member/src/authority_publish.in
check authority_coalesce crates/tidefs-local-member/src/authority_coalesce.in
check authority_coalesce_retry crates/tidefs-local-member/src/authority_coalesce_retry.in
check authority_retire_only crates/tidefs-local-member/src/authority_retire_only.in
check authority_source_rank crates/tidefs-local-member/src/authority_source_rank.in
check authority_match_fallback crates/tidefs-local-member/src/authority_match_fallback.in
check authority_stage_candidate crates/tidefs-local-member/src/authority_stage_candidate.in
check authority_recycle_candidate crates/tidefs-local-member/src/authority_recycle_candidate.in
check authority_capacity_retry crates/tidefs-local-member/src/authority_capacity_retry.in
check authority_stage_obsolete crates/tidefs-local-member/src/authority_stage_obsolete.in
check authority_unlink crates/tidefs-local-member/src/authority_unlink.in
check pack_prepare_order crates/tidefs-local-member/src/pack_prepare_order.in
check authority_mark crates/tidefs-local-member/src/authority_mark.in
check authority_unmarked crates/tidefs-local-member/src/authority_unmarked.in
check authority_page crates/tidefs-local-member/src/authority_page.in
check native_image_guard crates/tidefs-block-kmod/src/pack_image_publish.in
check native_move_guard crates/tidefs-block-kmod/src/pack_move_guard.in
