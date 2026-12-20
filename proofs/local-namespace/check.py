#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check namespace proofs and compare emitted expressions with the ones used by Rust."""
import argparse
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

here = Path(__file__).resolve().parent
destination = here.parents[1] / 'crates/tidefs-local-member/src'
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--write', action='store_true', help='replace the checked-in expression after verification')
args = parser.parse_args()

with tempfile.TemporaryDirectory(prefix='tidefs-namespace-') as tmp:
    work = Path(tmp)
    shutil.copyfile(here.parent / 'local-root/AuthenticatedMappingResize.v', work / 'AuthenticatedMappingResize.v')
    subprocess.run(['rocq', 'c', '-q', 'AuthenticatedMappingResize.v'], cwd=work, check=True)
    for unit in ('NativeNamedResize', 'Rename', 'RenameRust', 'RenameEffects', 'EmitRenameEffects', 'NativeRename', 'NativeCrossRename', 'NativeMoveAccounting', 'NativeMovePaths', 'NativeManifestSplit', 'NativeMoveSplitJoin', 'NativeMoveJoin', 'NativeMoveLeaf', 'NativeMoveReadback', 'NativeRetainedPairs', 'NativeHardLink', 'NativeAliasUnlink', 'NativeAliasMove', 'NativeAppendOffset', 'NativeDirectoryMove', 'NativeDirectoryReplacement', 'NativeExchange', 'NativeLinkedCheckpoint', 'NativePendingAlias', 'NativeReplace', 'NativeLinkedVictim', 'NativeRmdir', 'NativeSuccessorHandoff', 'NativeRetainedFrontier', 'NativeManifestRows', 'NativeDirSync', 'NativeResidentChunk', 'MountedReplacement', 'NativeDetached', 'NativeWritableVictim', 'LastLink', 'EmitLastLink', 'HardLink', 'PinSweep', 'HandleSerial',
                 'OpenIssue', 'EmitPinSweep', 'EmitHandleSerial', 'EmitOpenIssue', 'VolumeRange', 'EmitVolumeRange', 'LiveDirectory', 'EmitLiveDirectory', 'LiveLookup', 'EmitLiveLookup',
                 'PinBinding', 'EmitPinBinding', 'PinAdvance', 'FileWindow', 'EmitFileWindow', 'DenseSeek', 'DenseResize', 'SparseWrite', 'CarryWrite', 'TrimWrite', 'MappedZero', 'VolumeResize'):
        src = unit + '.v'
        shutil.copyfile(here / src, work / src)
        subprocess.run(['rocq', 'c', '-q', '-output-directory', '.', src], cwd=work, check=True)
    subprocess.run(['rocqchk', '-silent', 'NativeNamedResize', 'EmitRenameEffects', 'NativeRename', 'NativeCrossRename', 'NativeMoveAccounting', 'NativeMovePaths', 'NativeManifestSplit', 'NativeMoveSplitJoin', 'NativeMoveJoin', 'NativeMoveLeaf', 'NativeMoveReadback', 'NativeRetainedPairs', 'NativeHardLink', 'NativeAliasUnlink', 'NativeAliasMove', 'NativeAppendOffset', 'NativeDirectoryMove', 'NativeDirectoryReplacement', 'NativeExchange', 'NativeLinkedCheckpoint', 'NativePendingAlias', 'NativeReplace', 'NativeLinkedVictim', 'NativeRmdir', 'NativeSuccessorHandoff', 'NativeRetainedFrontier', 'NativeManifestRows', 'NativeDirSync', 'NativeResidentChunk', 'MountedReplacement', 'NativeDetached', 'NativeWritableVictim', 'EmitLastLink', 'HardLink', 'EmitPinSweep', 'EmitHandleSerial', 'EmitOpenIssue', 'EmitVolumeRange', 'EmitLiveDirectory', 'EmitLiveLookup', 'EmitPinBinding', 'PinAdvance', 'EmitFileWindow', 'DenseSeek', 'DenseResize', 'SparseWrite', 'CarryWrite', 'TrimWrite', 'MappedZero', 'VolumeResize'], cwd=work, check=True)
    theorems = ['plan_exact', 'exchange_observations', 'move_observations', 'no_change', 'compiled_exact',
                'edits_refine', 'compiled_rename_refines', 'scan_exact', 'eviction_exact', 'table_refinement',
                'NativeRename.unpublished_keeps_projection', 'NativeRename.replace_preserves_held_binding',
                'NativeRename.detached_cannot_publish',
                'NativeCrossRename.selected_exact', 'NativeCrossRename.prepared_keeps_both_old',
                'NativeCrossRename.repair_selects_only_exact', 'NativeCrossRename.repair_rejects_split',
                'NativeMoveAccounting.plan_guard', 'NativeMoveAccounting.wrong_source_or_occupied_destination',
                'NativeMoveAccounting.selected_names_exact', 'NativeMoveAccounting.exact_cold_accounting',
                'NativeMoveAccounting.no_inode_link_count_changes', 'NativeMoveAccounting.next_names_remain_unique',
                'NativeMovePaths.checked_matches_cold', 'NativeMovePaths.walk_read_bound',
                'NativeMovePaths.foreign_view_reads_nothing', 'NativeMovePaths.fault_never_authorizes',
                'NativeMovePaths.admissible_move_has_exact_source_and_vacancy', 'NativeMovePaths.two_paths_read_bound',
                'NativeMovePaths.one_path_is_enough', 'NativeMovePaths.observed_move_has_same_cold_plan',
                'NativeMovePaths.vacancy_at_split', 'NativeMovePaths.unavailable_branch_is_not_vacant',
                'NativeMovePaths.exhausted_branch_is_not_vacant',
                'NativeManifestSplit.repack_capacity', 'NativeManifestSplit.push_child_order',
                'NativeManifestSplit.staged_root_matches_cold', 'NativeManifestSplit.staged_pages_bound',
                'NativeManifestSplit.promoted_root_capacity', 'NativeManifestSplit.insert_and_split_matches_cold',
                'NativeManifestSplit.insert_and_split_matches_cold_rows', 'NativeManifestSplit.two_split_plans_funded',
                'NativeManifestSplit.split_full_leaf_and_root',
                'NativeManifestSplit.repack_capacity_two', 'NativeMoveSplitJoin.plan_admits_exact_predecessors',
                'NativeMoveSplitJoin.admitted_plan_matches_cold', 'NativeMoveSplitJoin.combined_root_fits',
                'NativeMoveSplitJoin.combined_cost_bounded', 'NativeMoveSplitJoin.admitted_plan_stays_within_credit',
                'NativeMoveSplitJoin.split_through_shared_parent_and_root',
                'NativeMoveSplitJoin.no_partial_plan_with_one_page_missing',
                'NativeMoveSplitJoin.no_plan_from_stale_view_or_wrong_reference',
                'NativeMoveSplitJoin.no_plan_from_duplicate_reference',
                'NativeMoveJoin.join_needs_both_exact', 'NativeMoveJoin.join_preserves_other_references',
                'NativeMoveJoin.join_refuses_stale_or_overlapping', 'NativeMoveJoin.swap_edits_same_join',
                'NativeMoveJoin.funded_join', 'NativeMoveJoin.no_half_join',
                'NativeMoveLeaf.leaf_plan_exact', 'NativeMoveLeaf.leaf_plan_keeps_order',
                'NativeMoveLeaf.leaf_plan_exact_delta', 'NativeMoveLeaf.leaf_plan_overflow_refuses',
                'NativeMoveLeaf.single_replacement_leaf', 'NativeMoveLeaf.equal_row_count_does_not_fit',
                'NativeMoveLeaf.stale_same_leaf_refuses',
                'NativeMoveReadback.installed_needs_exact_readback',
                'NativeMoveReadback.verify_uses_only_changed_refs', 'NativeMoveReadback.uncertain_installs_no_successor',
                'NativeMoveReadback.changed_pages_checked_without_reading_kept_page',
                'NativeMoveReadback.same_interval_wrong_record_refuses', 'NativeMoveReadback.wrong_cursor_refuses_despite_exact_root',
                'NativeMoveReadback.short_read_allowance_refuses', 'NativeMoveReadback.lost_changed_page_refuses',
                'NativeMoveReadback.failed_kept_observation_prevents_install',
                'NativeMoveReadback.kept_identity_does_not_observe_media',
                'NativeMoveReadback.successful_plan_does_not_discharge_installed_check',
                'NativeRetainedPairs.carried_payload_and_receipt_unchanged',
                'NativeRetainedPairs.retained_subtree_survives_fresh_append',
                'NativeRetainedPairs.checked_cut_agrees_after_fresh_append',
                'NativeRetainedPairs.changing_only_the_receipt_changes_the_pair',
                'NativeRetainedPairs.authority_key_cannot_supply_a_kept_receipt',
                'NativeHardLink.refused_link_unchanged', 'NativeHardLink.prepared_link_unchanged',
                'NativeHardLink.selected_alias_exact', 'NativeHardLink.repair_selects_exact_alias',
                'NativeHardLink.repair_refuses_missing_link_increment',
                'NativeAliasUnlink.refused_alias_unlink_unchanged', 'NativeAliasUnlink.prepared_alias_unlink_invisible',
                'NativeAliasUnlink.selected_alias_unlink_exact', 'NativeAliasUnlink.repair_selects_only_exact_unlink',
                'NativeAliasUnlink.repair_refuses_undecremented_count',
                'NativeAliasUnlink.writer_cannot_enter_detach', 'NativeAliasUnlink.clean_writer_alias_removal',
                'NativeAliasUnlink.ineligible_base_cannot_stage_alias',
                'NativeAliasMove.move_preserves_source_inode',
                'NativeAliasMove.exact_move_identifies_one_added_and_removed_name',
                'NativeAliasMove.recover_only_exact_move',
                'NativeAppendOffset.noappend_keeps_explicit_offset',
                'NativeAppendOffset.append_advances_only_by_accepted_prefix',
                'NativeAppendOffset.serialized_alias_appends',
                'NativeAppendOffset.failed_selection_keeps_descriptor',
                'NativeAppendOffset.positional_success_keeps_descriptor',
                'NativeDirectoryMove.admitted_path_cannot_contain_source',
                'NativeDirectoryMove.moving_subtree_keeps_its_prefix',
                'NativeDirectoryMove.counts_transfer_only_on_crossing',
                'NativeDirectoryMove.selecting_exact_move_keeps_subtree',
                'NativeDirectoryMove.nonmatching_move_cannot_replace_predecessor',
                'AuthenticatedMappingResize.at_most_one_chunk_straddles',
                'AuthenticatedMappingResize.aligned_cut_needs_no_boundary_rewrite',
                'NativeNamedResize.failed_publication_keeps_view',
                'NativeNamedResize.stale_incarnation_cannot_resize',
                'NativeNamedResize.padding_projects_exact_materialized_prefix',
                'NativeNamedResize.aligned_extension_allocates_no_payload',
                'NativeNamedResize.sparse_replay_fits_original_prefix',
                'NativeNamedResize.sparse_replay_materializes_same_bytes',
                'NativeNamedResize.sparse_write_uses_only_two_grains',
                'NativeNamedResize.sparse_cut_in_hole_stages_no_boundary',
                'NativeNamedResize.sparse_boundary_keeps_exact_row_prefix',
                'NativeNamedResize.sparse_cut_drops_all_rows_at_or_after_eof',
                'NativeNamedResize.sparse_charge_is_stored_bytes_not_eof',
                'NativeNamedResize.all_hole_replay_fits_write',
                'NativeNamedResize.all_hole_replay_contains_required',
                'NativeNamedResize.all_hole_replay_preserves_byte',
                'NativeNamedResize.all_hole_replay_keeps_eof',
                'NativeNamedResize.new_eof_is_exact',
                'NativeNamedResize.kept_prefix_is_exact',
                'NativeNamedResize.extension_reads_holes',
                'NativeNamedResize.removed_suffix_cannot_return',
                'NativeNamedResize.selection_preserves_identity',
                'NativeNamedResize.other_inode_unchanged',
                'NativeDirectoryReplacement.no_replace_or_cycle_refuses',
                'NativeDirectoryReplacement.nonempty_refuses',
                'NativeDirectoryReplacement.exact_replacement',
                'NativeDirectoryReplacement.no_partial_selection',
                'NativeDirectoryReplacement.replacement_counts',
                'NativeDirectoryReplacement.held_displaced_never_retargets',
                'NativeExchange.no_missing_binding',
                'NativeExchange.same_inode_keeps',
                'NativeExchange.either_cycle_refuses',
                'NativeExchange.swap_both_bindings',
                'NativeExchange.keeps_inode_allocation_and_held_data',
                'NativeExchange.reparent_preserves_subtree_and_excludes_its_root',
                'NativeExchange.mixed_parent_counts',
                'NativeExchange.replay_keeps_predecessor_unless_exact',
                'NativeExchange.selected_swap_is_whole',
                'NativeLinkedCheckpoint.no_unlinked_checkpoint', 'NativeLinkedCheckpoint.all_aliases_keep_one_identity',
                'NativeLinkedCheckpoint.both_cuts_preserve_acknowledged_bytes', 'NativeLinkedCheckpoint.retire_only_after_confirmation',
                'NativeLinkedCheckpoint.repair_preserves_binding_and_payload',
                'NativePendingAlias.unqualified_never_stages', 'NativePendingAlias.before_selection_keeps_ack_and_names',
                'NativePendingAlias.selection_changes_only_one_edge_and_installs_ack', 'NativePendingAlias.only_combined_candidate_may_seal',
                'NativeRetainedFrontier.warm_requires_exact_frontier', 'NativeRetainedFrontier.changed_boundary_fences',
                'NativeRetainedFrontier.append_and_checkpoint_invalidate', 'NativeRetainedFrontier.fence_cannot_reacquire',
                'NativeRetainedFrontier.only_confirmation_establishes_frontier', 'NativeRetainedFrontier.new_placement_excludes_old',
                'NativeDirSync.native_dirsync_needs_no_publication', 'NativeDirSync.native_dirsync_names_exact_acked_floor',
                'NativeDirSync.native_dirsync_cannot_acknowledge_fenced', 'NativeDirSync.native_dirsync_is_readonly_noop',
                'NativeSuccessorHandoff.untouched_record', 'NativeSuccessorHandoff.staged_records_are_new',
                'NativeSuccessorHandoff.readback_agrees', 'NativeSuccessorHandoff.checked_handoff', 'NativeSuccessorHandoff.publication_changes_view_and_cursor_together',
                'NativeSuccessorHandoff.uncertain_has_no_live_view',
                'NativeRmdir.unsealed_never_removes', 'NativeRmdir.nonempty_never_removes',
                'NativeRmdir.exact_rmdir', 'NativeRmdir.held_directory_retains_identity',
                'NativeLinkedVictim.move_keeps_victim_live',
                'NativeLinkedVictim.next_held_write_is_durable_on_surviving_inode',
                'NativeLinkedVictim.unselected_move_keeps_predecessor',
                'NativeLinkedVictim.repair_requires_exact_link_update',
                'NativeReplace.replace_exact', 'NativeReplace.only_displaced_inode_retires',
                'NativeReplace.unsealed_never_changes_names_or_inode_set', 'NativeReplace.open_pin_outlives_replacement',
                'NativeManifestRows.found_address_checks_role_and_owner', 'NativeManifestRows.unique_binding_matches_scan',
                'NativeManifestRows.index_is_not_authority', 'NativeResidentChunk.no_witness_from_cold_or_prepare', 'NativeResidentChunk.a_different_record_cannot_hit',
                'NativeResidentChunk.equal_verified_record_returns_equal_bytes', 'NativeResidentChunk.shared_extent_still_consumes_graph_budget',
                'MountedReplacement.matches_exact', 'MountedReplacement.redo_exact',
                'MountedReplacement.stale_base_refused', 'MountedReplacement.redo_cannot_apply_twice',
                'MountedReplacement.another_link_keeps_inode', 'MountedReplacement.last_link_open_is_orphan',
                'MountedReplacement.last_link_closed_is_retired', 'MountedReplacement.uncovered_ack_recovers_named_result',
                'MountedReplacement.covered_does_not_repeat', 'MountedReplacement.prepared_ignores_tail',
                'MountedReplacement.uncertain_head_refuses', 'MountedReplacement.reclaim_requires_no_reference',
                'NativeDetached.no_fenced_edit', 'NativeDetached.linked_still_uses_writer',
                'NativeDetached.detached_requires_source', 'NativeDetached.refused_keeps_pin',
                'NativeDetached.same_birth_sees_edit', 'NativeDetached.different_birth_unchanged',
                'NativeDetached.detached_edit_is_not_a_publication', 'NativeDetached.crash_does_not_restore_pin_edit',
                'NativeDetached.last_reference_releases_private_bytes', 'NativeDetached.retained_reference_blocks_eviction',
                'NativeDetached.ordinary_pending_does_not_detach',
                'NativeDetached.ordinary_pin_requires_confirmed_clean_removal',
                'NativeDetached.ordinary_edit_charges_peak',
                'NativeWritableVictim.failed_or_pending_rename_has_no_live_pin',
                'NativeWritableVictim.detached_edit_keeps_selected_move',
                'table_domain', 'detached_open', 'unlink_covered', 'rename_covered', 'link_covered', 'run_prune_refines',
                'HardLink.admission_exact', 'HardLink.refused_unchanged', 'HardLink.alias_exact', 'HardLink.no_displaced_inode',
                'live_pin_preserved', 'idle_detached_released', 'file_ref_exact', 'serial_exact', 'strictly_fresh',
                'no_room_no_prepare', 'failed_prepare_no_issue', 'success_installs_once', 'preserves_session',
                'VolumeRange.range_exact', 'VolumeRange.range_fault', 'VolumeRange.hole_bytes', 'VolumeRange.append_piece_exact',
                'LiveDirectory.resolve_exact', 'LiveDirectory.resolve_local', 'LiveDirectory.capture_exact', 'LiveDirectory.capture_local', 'LiveDirectory.directory_exact',
                'LiveLookup.missing_exact', 'LiveLookup.found_exact', 'LiveLookup.hit_fault',
                'PinAdvance.refused_preserves_pins', 'PinAdvance.each_serial_exact',
                'PinAdvance.matching_serial_follows', 'PinAdvance.other_serial_stays',
                'PinBinding.linked_exact', 'PinBinding.detached_exact', 'PinBinding.fault_not_unlink', 'FileWindow.window_exact', 'FileWindow.slice_exact',
                'FileWindow.unverified_fault', 'FileWindow.empty_exact', 'FileWindow.fetch_within', 'DenseSeek.program_exact',
                'DenseResize.keep_exact', 'DenseResize.plan_bytes', 'DenseResize.resize_length', 'DenseResize.regrow_prefix',
                'DenseSeek.dense_data', 'DenseSeek.only_hole', 'DenseSeek.past_end',
                'SparseWrite.hole_exact', 'SparseWrite.stored_exact', 'SparseWrite.reads_exactly', 'SparseWrite.partial_zero_stored',
                'CarryWrite.overlay_exact', 'CarryWrite.absent_source_never_carried', 'CarryWrite.cost_exact', 'CarryWrite.budget_exact',
                'TrimWrite.trim_exact', 'TrimWrite.stable_trim', 'TrimWrite.write_publishes', 'TrimWrite.trim_receipt', 'TrimWrite.wire_exact',
                'MappedZero.ordinary_exact', 'MappedZero.zero_mapping', 'MappedZero.zero_present_exact', 'MappedZero.zero_hole_exact',
                'VolumeResize.last_sufficient', 'VolumeResize.noop_no_mutation', 'VolumeResize.protected_no_mutation',
                'VolumeResize.changed_budget', 'VolumeResize.growth_preserves',
                'VolumeResize.observe_exact', 'VolumeResize.mixed_no_writer', 'VolumeResize.change_requires_clean']
    (work / 'Audit.v').write_text('Require Import AuthenticatedMappingResize NativeNamedResize Rename RenameRust RenameEffects NativeRename NativeCrossRename NativeMoveAccounting NativeMovePaths NativeManifestSplit NativeMoveSplitJoin NativeMoveJoin NativeMoveLeaf NativeMoveReadback NativeRetainedPairs NativeHardLink NativeAliasUnlink NativeAliasMove NativeAppendOffset NativeDirectoryMove NativeDirectoryReplacement NativeExchange NativeLinkedCheckpoint NativePendingAlias NativeReplace NativeLinkedVictim NativeRmdir NativeSuccessorHandoff NativeRetainedFrontier NativeManifestRows NativeDirSync NativeResidentChunk MountedReplacement NativeDetached NativeWritableVictim LastLink HardLink PinSweep HandleSerial OpenIssue VolumeRange LiveDirectory LiveLookup PinBinding PinAdvance FileWindow DenseSeek DenseResize SparseWrite CarryWrite TrimWrite MappedZero VolumeResize.\n' + ''.join(
        f'Print Assumptions {name}.\n' for name in theorems))
    audit = subprocess.check_output(['rocq', 'c', '-q', 'Audit.v'], cwd=work, text=True)
    if audit.splitlines() != ['Closed under the global context'] * len(theorems):
        raise SystemExit('unexpected proof assumptions:\n' + audit)
    # Strip only Rocq's display wrapper. Never translate or repair the payload.
    adapter = here.parents[1] / 'apps/tidefs-posix-filesystem-adapter-daemon/src'
    shared = destination.parent.parent / 'tidefs-canonical-frame/src'
    for rendered, artifact in [('rename-policy', shared / 'rename_policy.inc'),
                               ('rename-edits', shared / 'rename_edits.inc'),
                               ('last-link', shared / 'last_link.inc'),
                               ('hard-link', shared / 'hard_link.inc'),
                               ('volume-range', destination / 'volume_range.inc'),
                               ('live-directory', destination / 'live_directory.inc'),
                               ('held-filesystem', destination / 'held_filesystem.inc'),
                               ('live-lookup', destination / 'live_lookup.inc'),
                               ('pin-binding', destination / 'pin_binding.inc'),
                               ('pin-advance', destination / 'pin_advance.inc'),
                               ('pin-read', destination / 'pin_read.inc'),
                               ('dense-seek', destination / 'dense_seek.inc'),
                               ('resize-verified', destination / 'resize_verified.inc'),
                               ('sparse-store', destination / 'sparse_store.inc'),
                               ('chunk-change', destination / 'chunk_change.inc'),
                               ('trim-publish', destination / 'trim_publish.inc'),
                               ('zero-mapping', destination / 'zero_mapping.inc'),
                               ('volume-resize', destination / 'volume_resize.inc'),
                               ('resize-admission', destination / 'resize_admission.inc'),
                               ('pin-sweep', destination / 'pin_sweep.inc'),
                               ('handle-serial', destination / 'handle_serial.inc'),
                               ('pin-external', adapter / 'pin_external.inc'),
                               ('pin-guest-external', here.parents[1] / 'crates/tidefs-guest-ring/src/pin_external.inc'),
                               ('open-issue', adapter / 'canonical_mount/open_issue.inc')]:
        output = (work / (rendered + '.out')).read_text(encoding='ascii')
        expr = re.fullmatch(r'\s*=\s*"([^"]+)"\s*:\s*string\s*', output)
        if not expr:
            raise SystemExit('unexpected Rocq output; refusing to generate policy')
        expected = ('// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
                    '// Generated by proofs/local-namespace/check.py --write.\n'
                    + expr[1] + '\n').encode('ascii')
        if args.write:
            artifact.write_bytes(expected)
        elif artifact.read_bytes() != expected:
            raise SystemExit(f'{artifact.name} differs from checked model')
    print(f'{len(theorems)} closed theorems; production namespace expressions match')
