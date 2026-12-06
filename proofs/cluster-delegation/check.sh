#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
src=$(cd "$(dirname "$0")" && pwd -P)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-delegation.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
cp "$src/Holder.v" "$src/CountedHolder.v" "$src/StageDrain.v" "$src/PeerFrame.v" "$src/PairLookup.v" "$src/CachePublish.v" "$src/SparseFill.v" "$src/PeerCache.v" "$src/Reservations.v" "$src/TryAcquire.v" "$src/InFlightOffer.v" "$src/CommittedPrefix.v" "$src/CommittedWrite.v" "$src/WriterRead.v" "$src/WriteHistory.v" "$src/WriterWait.v" "$src/QueueRecall.v" "$src/ReturnWire.v" "$src/ReleaseReceipt.v" "$src/RecallWorker.v" "$src/SplitIngress.v" "$src/AlignedBlock.v" "$src/DeviceDrain.v" "$src/VoterReply.v" "$src/EmitReturn.v" "$src/Extract.v" "$src/handoff.ml" "$tmp/"
cd "$tmp"
for m in Holder CountedHolder StageDrain PeerFrame PairLookup CachePublish SparseFill PeerCache Reservations TryAcquire InFlightOffer CommittedWrite WriterRead WriteHistory CommittedPrefix WriterWait QueueRecall VoterReply ReturnWire ReleaseReceipt RecallWorker SplitIngress AlignedBlock DeviceDrain EmitReturn Extract; do coqc -q -output-directory . "$m.v"; done
coqchk -silent Reservations TryAcquire InFlightOffer CommittedWrite WriterRead WriteHistory CommittedPrefix WriterWait QueueRecall Holder CountedHolder StageDrain PeerFrame PairLookup CachePublish SparseFill PeerCache VoterReply ReturnWire ReleaseReceipt RecallWorker SplitIngress AlignedBlock DeviceDrain
python3 "$src/return_record.py"
set -- return_permanent no_resurrection read_grant_cannot_write cannot_return_undrained no_competing_writer release_exact qualified_return_exact reachable_good begin_count finish_count ready_exact recalled_fill_cannot_publish publish_requires_read_view writer_waits_for_each_committed_return durable_prefix replay_preserves_earlier_decisions reply_unique_context distinct_targets_require_distinct_tls_peers partial_cannot_advance_past_batch delivered_offer_backed_or_retired delayed_offer_cannot_admit_after_removal no_matching_completion_no_return quarantine_no_return_even_after_matching_completion recalled_write_no_change changed_root_requires_open_writer saved_result_survives_retry first_decision_deduplicates historical_reply_exact historical_reply_persists witnessed_exact accepted_hole_has_no_allocation verified_frames_cannot_override_recall send_at_most_once_after_post wrong_ready_does_not_authorize old_attempt_never_issues retry_grant_requires_live_row try_respects_exclusion writer_read_exact_root closing_writer_stages_nothing recalled_writer_drops_staged_bytes ack_requires_exact_release closing_does_not_ack queue_closes_every_row queue_stops_committed_writes cancel_is_owner_and_ticket_bound cancel_preserves_all_recalls queued_writer_still_needs_each_release pause_keeps_permit no_ready_no_worker_return worker_replaces_only_forward worker_ack_exact worker_receipt_final split_ingress_bounded ordinary_trace_keeps_return_slots return_admission_under_ordinary_load full_return_cannot_borrow_ordinary aligned_block_frame_pair admitted_range_needs_at_most_two one_block_exact one_block_preserves_neighbour unknown_blocks_flush ack_not_teardown detach_requires_clean_close unknown_preserves_operand device_pin_survives_without_clean_close device_removed_alone_never_detaches consumer_detach_needs_both refused_observer_stays_stranded stranded_observer_never_emits reciprocal_pair closed_peer_not_discoverable retired_pair_endpoint_refuses metadata_only_has_no_payload old_map_cannot_select peer_change_requires_reference recalled_peer_neither_copies_nor_installs
printf 'Require Import Holder CountedHolder StageDrain PeerFrame PairLookup CachePublish SparseFill PeerCache Reservations TryAcquire InFlightOffer CommittedWrite WriterRead WriteHistory CommittedPrefix WriterWait QueueRecall VoterReply ReturnWire ReleaseReceipt RecallWorker SplitIngress AlignedBlock DeviceDrain.\n' > Audit.v
for t in "$@"; do
  printf 'Print Assumptions %s.\n' "$t" >> Audit.v
  echo 'Closed under the global context' >> expected
done
coqc -q Audit.v > audit
diff -u expected audit
ocamlc -o handoff holder.mli holder.ml handoff.ml
./handoff
