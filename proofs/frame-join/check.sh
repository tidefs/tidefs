#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Check the file receipt, matcher, scheduled command register and completion handshake without a board.
set -eu
if [ "$#" -ne 1 ]; then echo 'usage: check.sh KOIKA_COQ_DIR' >&2; exit 2; fi
koika=$(cd "$1" && pwd -P)
src=$(cd "$(dirname "$0")" && pwd -P)
scratch=$(mktemp -d "${TMPDIR:-/tmp}/tidefs-receipt-proof.XXXXXX")
trap 'rm -rf "$scratch"' EXIT
for m in FrameJoin ReceiptRefinement FileProducer ReceiptABI FileDelivery RegisterFrame SlotIdentity SlotCycle ReadPort SlotPort SlotHold SlotRelease SlotRetire SlotStable SlotVerdict WriteProjection ReceiptTree ReceiptWrite ReceiptCycle ReceiptOrigin ReceiptLifetime BeatWrite EventCycle BeatCount BeatHistory FrameFlags FlagCycle FrameLayout FlagHistory PlanPath HashLoadTree HashBus HashLoad HashCycle HashPair LeafTree LeafSeed LeafLoad LeafStart MessageSchedule RoundWrite RoundCycle RoundHistory MixRound QuarterProof MixLayer MixSite MixValue MixPath MixStore MixCycle FoldTree FoldValue FoldPath FoldWrite FoldCycle FoldIndex FoldHistory ChunkTree ChunkGuard ChunkRuns ChunkData ChunkSelect ChunkCycle ChunkHistory ParentTree ParentGuard ParentRuns ParentData ParentCycle ParentHistory; do cp "$src/$m.v" "$scratch/"; done
for m in ReceiptMatch FrameHash FrameCheck FrameVerify VerifyCircuit; do cp "$src/../../gateware/frame/$m.v" "$scratch/"; done
cd "$scratch"
for m in FrameJoin ReceiptMatch ReceiptRefinement FileProducer ReceiptABI FileDelivery FrameHash FrameCheck FrameVerify VerifyCircuit RegisterFrame SlotIdentity SlotCycle ReadPort SlotPort SlotHold SlotRelease SlotRetire SlotStable SlotVerdict WriteProjection ReceiptTree ReceiptWrite ReceiptCycle ReceiptOrigin ReceiptLifetime BeatWrite EventCycle BeatCount BeatHistory FrameFlags FlagCycle FrameLayout FlagHistory PlanPath HashLoadTree HashBus HashLoad HashCycle HashPair LeafTree LeafSeed LeafLoad LeafStart MessageSchedule RoundWrite RoundCycle RoundHistory MixRound QuarterProof MixLayer MixSite MixValue MixPath MixStore MixCycle FoldTree FoldValue FoldPath FoldWrite FoldCycle FoldIndex FoldHistory ChunkTree ChunkGuard ChunkRuns ChunkData ChunkSelect ChunkCycle ChunkHistory ParentTree ParentGuard ParentRuns ParentData ParentCycle ParentHistory; do coqc -q -R "$koika" Koika "$m.v"; done
coqchk -silent -R "$koika" Koika FlagHistory RoundHistory QuarterProof MixLayer MixCycle FoldHistory ChunkHistory ParentHistory
for thm in match_true_iff latch_exact receipt_tick_refines wire_exact produced_word_is_published compiled_command_word port_identity callback_exact compiled_stall compiled_retirement port_stable_iff stable_payload compiled_receipt compiled_receipt_origin receipt_edge_refines file_receipt_edge capture_is_write compiled_capture_clears stable_receipt_history compiled_count data_pins event_capture frame_count_history stable_frame_count stable_after_capture compiled_header compiled_padding data_layout checked_words stable_frame_layout compiled_block_pair quiet_low compiled_block_after_wait compiled_leaf_start compiled_middle_round compiled_schedule_prefix leaf_final_round_words g_refines round_executes compiled_mix_step compiled_mix_prefix leaf_final_round_state compiled_body_finish ordinary_leaf_block compiled_chunk_finish chunk_ending_leaf_block compiled_parent_finish compiled_root_finish parent_block root_block final_parent_to_digest; do
  printf 'Require Import ReceiptRefinement FileDelivery SlotCycle SlotPort SlotHold SlotRetire SlotVerdict ReceiptCycle ReceiptOrigin ReceiptLifetime BeatCount BeatHistory FlagCycle FrameLayout FlagHistory HashPair LeafStart RoundCycle RoundHistory QuarterProof MixLayer MixCycle FoldCycle FoldHistory ChunkCycle ChunkHistory ParentCycle ParentHistory.\nPrint Assumptions %s.\n' "$thm" > Audit.v
  coqc -q -R "$koika" Koika Audit.v > audit.log
  grep -qx 'Closed under the global context' audit.log || { cat audit.log >&2; exit 1; }
  echo "Checked $thm (closed under the global context)"
done
