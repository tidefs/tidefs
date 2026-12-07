#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check the rename theorems and compare the emitted expression with the one Rust includes."""
import argparse
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

here = Path(__file__).resolve().parent
root = here.parents[1]
member = root / 'crates/tidefs-local-member/src'
adapter = root / 'apps/tidefs-posix-filesystem-adapter-daemon/src'
parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--write', action='store_true', help='replace the checked-in expression after verification')
args = parser.parse_args()

def rocq_string(line):
    # Rocq prints embedded quotation marks twice; these are not JSON escapes.
    match = re.fullmatch(r'"((?:[^"]|"")*)"', line)
    if match is None:
        raise ValueError(f'not a printed Rocq string: {line!r}')
    return match[1].replace('""', '"')

with tempfile.TemporaryDirectory(prefix='tidefs-rename-') as tmp:
    work = Path(tmp)
    sector_units = ('RetainedSelection', 'RootHeader', 'RootReferences', 'RootSector',
                    'EmitHeader', 'EmitReferences', 'EmitSector', 'EmitSelection', 'LabelReview', 'EmitWriter', 'RepairReview')
    root_rs = {'EmitHeader': 'header.rs', 'EmitReferences': 'references.rs', 'EmitSector': 'sector.rs',
               'EmitSelection': 'selection.rs', 'EmitWriter': 'writer.rs', 'EmitRepair': 'repair.rs', 'EmitHeldRoot': 'held.rs', 'EmitGenesisScan': 'scan.rs', 'EmitRootCatalog': 'binding.rs'}
    line_modules = {u: member / 'root' / rs for u, rs in root_rs.items()}
    line_modules['EmitHeldBarrier'] = member / 'held_barrier.rs'
    line_modules['EmitSourceRoot'] = member / 'source_root.rs'
    line_modules['EmitGenesisReceipt'] = member / 'genesis_receipt.rs'
    line_modules['EmitPublishedView'] = member / 'published_view.rs'
    line_modules['EmitDatasetAdmission'] = member / 'dataset_admission.rs'
    line_modules['EmitHeldView'] = member / 'held_view.rs'
    line_modules['EmitRegularClaim'] = member / 'regular_claim.rs'
    line_modules['EmitImportScan'] = member / 'import_scan.rs'
    line_modules['EmitImportExtent'] = member / 'import_extent.rs'
    line_modules['EmitFlushReceipt'] = root / 'apps/tidefs-block-volume-adapter-daemon/src/flush_receipt.rs'
    line_modules['EmitDirectoryObservation'] = member / 'directory_observation.rs'
    line_modules['EmitPinObservation'] = member / 'pin_observation.rs'
    line_modules['EmitMount'] = adapter / 'mount_authority.rs'
    line_modules['EmitMountStartup'] = adapter / 'mount_startup.rs'
    line_modules['EmitWait'] = root / 'crates/tidefs-fuser/src/session/wait_policy.rs'
    line_modules['EmitInit'] = root / 'crates/tidefs-fuser/src/request/init_policy.rs'
    line_modules['EmitMountpoint'] = adapter / 'mountpoint.rs'
    line_modules['EmitAttrTarget'] = root / 'crates/tidefs-fuser/src/attr_target.rs'
    line_modules['EmitFileEnd'] = adapter / 'file_end.rs'
    line_modules['EmitExtent'] = member / 'edit_extent.rs'
    line_modules['EmitHeldFileEdit'] = member / 'held_file_edit.rs'
    line_modules['EmitRenameRefusal'] = member / 'rename_refusal.rs'
    line_modules['EmitRenameKeep'] = member / 'rename_keep.rs'
    line_modules['EmitMoveReceipt'] = member / 'move_receipt.rs'
    line_modules['EmitExchange'] = member / 'exchange.rs'
    line_modules['EmitUnlink'] = member / 'unlink.rs'
    line_modules['EmitNamePublication'] = member / 'name_publication.rs'
    line_modules['EmitHardLink'] = member / 'hard_link.rs'
    line_modules['EmitFileBirth'] = member / 'file_birth.rs'
    line_modules['EmitFileEditScope'] = member / 'file_edit_scope.rs'
    line_modules['EmitFileEditReceipt'] = member / 'file_edit_receipt.rs'
    line_modules['EmitFileEditAdmission'] = member / 'file_edit_admission.rs'
    line_modules['EmitNamespaceBarrier'] = member / 'namespace_barrier.rs'
    line_modules['EmitVolumeRootHealth'] = member / 'volume_root_health.rs'
    line_modules['EmitVolumePeers'] = member / 'volume_peers.rs'
    line_modules['EmitVolumeWhole'] = member / 'volume_scope.rs'
    line_modules['EmitLiveVolumeRead'] = member / 'live_volume_read.rs'
    line_modules['EmitVolumeFlush'] = member / 'volume_flush.rs'
    line_modules['EmitVolumeReceipt'] = member / 'volume_receipt.rs'
    line_modules['EmitTakeoverGraph'] = member / 'takeover_graph.rs'
    line_modules['EmitTakeoverBudget'] = member / 'takeover_budget.rs'
    line_modules['EmitFrontier'] = member / 'allocator_frontier.rs'
    line_modules['EmitNames'] = member / 'directory_names.rs'
    for unit in ('Rename', 'RenameRust', 'DirectoryStream', 'EmitDirectoryStream', 'HeldRoot', 'EmitHeldRoot', 'EmitHeldView', 'HeldBarrier', 'EmitHeldBarrier', 'SourceRoot', 'EmitSourceRoot', 'GenesisReceipt', 'DatasetAdmission', 'PublishedView', 'EmitPublishedView', 'EmitDatasetAdmission', 'RenameEffects', 'EmitRenameEffects', 'RenameGeneration', 'EmitRenameGeneration', 'LastLink', 'EmitLastLink',
                 'ScopeProjection', 'PinSweep', 'PinPlan', 'EmitPinSweep', 'LookupRefs', 'EmitLookupRefs', 'HandleSerial', 'EmitHandleSerial', 'OpenIssue', 'EmitOpenIssue', 'FileEnd', 'EmitFileEnd', 'Mountpoint', 'EmitMountpoint', 'AttrTarget', 'EmitAttrTarget', 'AttrAdmission', 'EmitAttrAdmission',
                 'HandleSession', 'EmitHandleSession', 'PinRefresh', 'EmitPinRefresh', 'FileKey', 'EmitFileKey',
                 'FileRevision', 'EmitFileRevision', 'SparseRow', 'EmitSparseRow', 'SparseRead', 'EmitSparseRead',
                 'SparseSeek', 'EmitSparseSeek', 'FileLength', 'EmitFileLength', 'EditLayout', 'EmitEditLayout',
                 'EditBytes', 'EmitEditBytes', 'EditReuse', 'EmitEditReuse', 'EditPreflight', 'EditRows', 'EmitEditPreflight',
                 'EditReserve', 'EmitEditReserve', 'RootPublication', 'WriterSchedule', 'RegularClaim', 'EmitRegularClaim', 'MountAdmission', 'EmitMount', 'MountStartup', 'EmitMountStartup', 'InitReply', 'EmitInit', 'SessionWait', 'EmitWait', 'EditPublication', 'EmitEditPublication',
                 'FrameJoin', 'FileProducer', 'EditFence', 'EmitEditFence', 'Resize', 'Row', 'Recovery', 'Leaf', 'Catalog',
                 'EmitRow', 'EmitLeaf', 'EmitCatalog', 'FileMapWire', 'EmitFileMapWire', 'FileMapCanonical', 'EmitFileMapScan',
                 'Frame', 'EmitFrame', 'RecoveredRead', 'EmitRecoveredRead', 'StagedMap', 'EmitStagedMap', 'EditReadback', 'EmitEditReadback', 'CrashFileView', 'EmitCrashFileView', 'NamespacePath', 'EmitNamespacePath',
                 *sector_units, 'RootCatalog', 'EmitRootCatalog', 'SelectedFile',
                 'Abandoned', 'ImportScan', 'ImportExtent', 'EmitImportScan', 'EmitImportExtent', 'Frontier', 'EmitFrontier', 'TakeoverBudget', 'TakeoverReview', 'EmitTakeoverBudget', 'LiveGraph', 'EmitLiveGraph', 'FilesystemTrace', 'EmitFilesystemTrace', 'PoolTrace', 'EmitPoolTrace',
                 'Names', 'EmitNames', 'Inodes', 'LinkedRows', 'EmitLinkedRows', 'InodeWriter', 'EmitInodeWriter',
                 'Manifest', 'ManifestAppend', 'EmitManifestAppend', 'CatalogWrite', 'EmitCatalogWrite', 'VolumeMapWrite', 'EmitVolumeMapWrite', 'VolumeRange', 'EmitVolumeRange', 'VolumeAppend', 'EmitVolumeAppend', 'VolumePublication', 'VolumeCut', 'GenesisScan', 'EmitGenesisScan', 'SelectedRepair', 'RepairAuthority', 'PredecessorCut', 'TakeoverGraph', 'CleanTakeover', 'EmitRepair', 'TakeoverReceipt', 'RootImage', 'GenesisImage', 'EmitGenesisReceipt', 'EmitRootImage', 'BarrierView', 'EmitTakeoverGraph', 'VolumeReceipt', 'VolumeAdmission', 'VolumeNeighbors', 'EmitVolumeReceipt', 'VolumeIoReply', 'EmitVolumeIoReply', 'FlushReceipt', 'EmitFlushReceipt', 'VolumeFlush', 'EmitVolumeFlush', 'LiveVolumeRead', 'EmitLiveVolumeRead', 'VolumeWhole', 'EmitVolumeWhole', 'VolumePeers', 'EmitVolumePeers', 'VolumeRootHealth', 'EmitVolumeRootHealth', 'NamespaceBarrier', 'EmitNamespaceBarrier', 'AttachmentPin', 'AttachmentBarrier','LiveFileMap','EmitLiveFileMap', 'FileEditAdmission', 'EmitFileEditAdmission', 'FileEditReceipt', 'FileEditBytes', 'EmitFileEditBytes', 'FileEditAllocation', 'EmitFileEditAllocation', 'FileEditScope', 'CheckedRowVisit', 'VisitProgram', 'EmitFileEditScope', 'FileEditPreview', 'EmitFileEditReceipt', 'FileBirth', 'HardLink', 'Unlink', 'EmitNamePublication', 'Exchange', 'EmitExchange', 'MoveReceipt', 'EmitMoveReceipt', 'RenameKeep', 'EmitRenameKeep', 'RenameDispatch', 'EditExtent', 'EmitExtent', 'UnchangedEdit', 'EmitUnchangedEdit', 'HeldFileEdit', 'EmitHeldFileEdit', 'AttachmentObserve', 'EmitAttachmentPin', 'PinObservation', 'DetachedPin', 'EmitDetachedPin', 'RenameRefusal', 'EmitRenameRefusal', 'DirectoryObservation', 'UnlinkAdmission', 'EmitUnlink', 'ReadOnlyDirectory', 'CreateCapacity', 'CreateAdmission', 'EmitFileBirth', 'ReadOnlyInode', 'NamedOpen', 'NamedReplace', 'LinkAdmission', 'EmitHardLink', 'PinEditAdmission', 'EmitPinObservation', 'EmitDirectoryObservation'):
        src = unit + '.v'
        source = here.parent / 'local-root' if unit in ('HeldRoot', 'EmitHeldRoot', 'EmitHeldView', 'HeldBarrier', 'EmitHeldBarrier', 'SourceRoot', 'EmitSourceRoot', 'GenesisReceipt', 'EmitGenesisReceipt', 'RootPublication', 'WriterSchedule', 'EmitRepair', 'FlushReceipt', 'EmitFlushReceipt', *sector_units) else here
        if unit in ('FrameJoin', 'FileProducer'):
            source = here.parent / 'frame-join'
        if unit in ('Row', 'Recovery', 'Leaf', 'EmitRow', 'EmitLeaf'):
            source = here.parent / 'volume-map'
        elif unit in ('Catalog', 'EmitCatalog'):
            source = here.parent / 'catalog'
        elif unit in ('Frame', 'EmitFrame'):
            source = here.parent / 'canonical-frame'
        elif unit in ('RootCatalog', 'EmitRootCatalog'):
            source = here.parent / 'root-catalog'
        elif unit in ('Abandoned', 'ImportScan', 'ImportExtent', 'EmitImportScan', 'EmitImportExtent', 'Frontier', 'EmitFrontier', 'TakeoverBudget', 'TakeoverReview', 'EmitTakeoverBudget', 'LiveGraph', 'EmitLiveGraph'):
            source = here.parent / 'local-allocator'
        elif unit in ('Names', 'EmitNames'):
            source = here.parent / 'directory-names'
        elif unit == 'Inodes':
            source = here.parent / 'inode-table'
        elif unit == 'Manifest':
            source = here.parent / 'filesystem-manifest'
        elif unit in ('RegularClaim', 'EmitRegularClaim'):
            source = here.parent / 'member-admission'
        elif unit in ('MountAdmission', 'EmitMount', 'SessionWait', 'EmitWait', 'MountStartup', 'EmitMountStartup', 'InitReply', 'EmitInit', 'EditExtent', 'EmitExtent', 'FileEnd', 'EmitFileEnd', 'Mountpoint', 'EmitMountpoint', 'AttrTarget', 'EmitAttrTarget', 'AttrAdmission', 'EmitAttrAdmission'):
            source = here.parent / 'mount-admission'
        elif unit == 'Resize':
            source = here.parent / 'local-resize'
        shutil.copyfile(source / src, work / src)
        output = subprocess.check_output(['rocq', 'c', '-w', '-deprecated', '-q', '-output-directory', '.', src], cwd=work, text=True)
        if unit in line_modules:
            rust = ''.join(rocq_string(line) + '\n' for line in output.splitlines())
            expected = subprocess.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=rust.encode(), cwd=work)
            artifact = line_modules[unit]
            if args.write:
                artifact.write_bytes(expected)
            elif artifact.read_bytes() != expected:
                raise SystemExit(f'{artifact.name} differs from shared root reader')
    subprocess.run(['rocqchk', '-silent', 'ScopeProjection', 'PinPlan', 'EmitSourceRoot', 'EmitAttrAdmission', 'EmitOpenIssue', 'EmitDirectoryStream', 'EmitDirectoryObservation', 'EmitRenameRefusal', 'EmitDetachedPin', 'EmitPinObservation', 'EmitAttachmentPin', 'EmitExtent', 'EmitUnchangedEdit', 'EmitHeldFileEdit', 'RenameDispatch', 'EmitRenameGeneration', 'EmitRenameEffects', 'EmitLastLink', 'EmitPinSweep', 'EmitLookupRefs', 'EmitHandleSerial', 'EmitHandleSession', 'EmitPinRefresh', 'EmitFileKey', 'EmitFileRevision', 'EmitSparseRow', 'EmitSparseRead', 'EmitSparseSeek', 'EmitFileLength', 'EmitEditLayout', 'EmitEditBytes', 'EmitEditReuse', 'EmitEditPreflight', 'EmitEditReserve', 'EmitEditPublication', 'EmitEditFence', 'EmitLeaf', 'EmitCatalog', 'EmitFileMapWire', 'EmitFileMapScan', 'EmitRecoveredRead', 'EmitFrame', 'EmitStagedMap', 'EmitEditReadback', 'EmitCrashFileView', 'EmitNamespacePath', 'SelectedFile', 'EmitLiveGraph', 'EmitFilesystemTrace', 'EmitPoolTrace', 'EmitLinkedRows', 'EmitInodeWriter', 'EmitManifestAppend', 'EmitCatalogWrite', 'EmitVolumeMapWrite', 'EmitVolumeRange', 'EmitVolumeAppend', 'VolumeCut', 'SelectedRepair', *line_modules], cwd=work, check=True)
    theorems = ['SourceRoot.permit_exact', 'SourceRoot.failed_scan_preserved', 'SourceRoot.stale_before_takeover', 'SourceRoot.admitted_exact', 'HeldBarrier.receipt_exact', 'HeldBarrier.no_owner', 'HeldBarrier.failed_sync', 'HeldBarrier.failed_graph', 'HeldBarrier.failed_target', 'SourceRoot.refused_dataset_before_repair', 'GenesisReceipt.receipt_exact', 'GenesisImage.exact', 'GenesisImage.physical_receipt', 'GenesisImage.lost_copy', 'PublishedView.published_exact', 'PublishedView.receipt_exact', 'DatasetAdmission.live_exact', 'DatasetAdmission.stage_exact', 'DatasetAdmission.reusable',
                'PinEditAdmission.refusal_exact','PinEditAdmission.permission_exact','PinEditAdmission.map_exact','PinEditAdmission.refused','PinEditAdmission.confirmed_cut','PinEditAdmission.authorized','PinEditAdmission.unreadable_fences',
                'ReadOnlyInode.missing','ReadOnlyInode.present','ReadOnlyInode.no_alias_if_missing','ReadOnlyInode.verified_exact','ReadOnlyInode.dispatch_absent','ReadOnlyInode.dispatch_ready','ReadOnlyInode.stat_bound','ReadOnlyInode.read_bound','ReadOnlyInode.seek_bound',
                'ReadOnlyDirectory.accepted','ReadOnlyDirectory.mounted','ReadOnlyDirectory.answers_both','ReadOnlyDirectory.cannot_fall_back',
                'DirectoryObservation.binds_edge','DirectoryObservation.listed','DirectoryObservation.lookup_exact','DirectoryObservation.confirmed_absence','DirectoryObservation.bad_metadata_never_empty',
                'RenameRefusal.lowered_exact','RenameRefusal.classify_exact','RenameRefusal.compare_exact','RenameRefusal.confirmed','RenameRefusal.acknowledged','RenameRefusal.stale_no_refusal',
                'DetachedPin.installed_when', 'DetachedPin.permitted_when', 'DetachedPin.unlink_issued', 'DetachedPin.replacement_issued', 'DetachedPin.cut_only', 'DetachedPin.absent_needs_seal', 'DetachedPin.linked_never_uses_seal', 'DetachedPin.provenance', 'DetachedPin.detached_reply',
                'AttachmentObserve.answers_requested_file', 'AttachmentObserve.no_crossed_observation', 'PinObservation.checked', 'PinObservation.linked_names', 'PinObservation.detached_has_no_name', 'PinObservation.unreadable_not_detached', 'PinObservation.admitted', 'PinObservation.read_exact', 'PinObservation.seek_exact', 'PinObservation.linked_or_detached',
                'EditExtent.resize_keep', 'EditExtent.resize_submit', 'EditExtent.write_empty', 'EditExtent.write_submit', 'EditExtent.write_reject', 'EditExtent.staged_bounded', 'EditExtent.compiled_exact',
                'UnchangedEdit.hit_exact', 'UnchangedEdit.keep_resize', 'UnchangedEdit.keep_empty', 'HeldFileEdit.keep_exact', 'HeldFileEdit.clipped_saturation', 'HeldFileEdit.acknowledged', 'HeldFileEdit.linked_identity', 'HeldFileEdit.byte_count', 'HeldFileEdit.resize_bytes', 'HeldFileEdit.unreadable_no_reply',
                'RenameGeneration.exhaustion_exact', 'RenameGeneration.submits_exact', 'RenameGeneration.aliases_at_limit', 'RenameGeneration.exchange_submission_exact', 'RenameGeneration.move_submission_exact',
                'RenameDispatch.route_correct', 'RenameDispatch.compiled_route', 'RenameDispatch.scheduled', 'RenameDispatch.success_action', 'RenameDispatch.publication_generation', 'RenameDispatch.acknowledged', 'RenameDispatch.through_recovery',
                'plan_exact', 'exchange_observations', 'move_observations', 'no_change', 'compiled_exact',
                'edits_refine', 'compiled_rename_refines', 'scan_exact', 'eviction_exact', 'table_refinement',
                'table_domain', 'detached_open', 'unlink_covered', 'rename_covered', 'link_covered', 'run_prune_refines',
                'protect_exact', 'retained_exact', 'placement_exact', 'dropped_witness',
                'live_pin_preserved', 'idle_detached_released', 'file_ref_exact', 'saturation_sticky', 'accounted',
                'absent_quiescent', 'live_protected', 'slot_exact', 'map_refines',
                'serial_exact', 'serial_refused', 'serial_bounds', 'strictly_fresh', 'issued_owned', 'sweep_rows_owned',
                'token_identity', 'stale_session_stutters', 'current_session_result', 'current_session_effect',
                'predecessor_exact', 'edit_one_exact', 'refresh_preserves', 'refresh_lookup', 'open_observation', 'PinRefresh.refusal_preserves_rows', 'PinRefresh.serial_after_report',
                'little_width', 'little_bytes', 'little_round_trip', 'u64_capacity', 'object_width', 'object_round_trip',
                'key_owner', 'key_exact', 'foreign_key_rejected', 'window_exact', 'future_exact', 'before_birth_exact',
                'file_window_exact', 'cow_window', 'no_future_chunk', 'hole_fields_exact', 'reference_only', 'hole_stride',
                'little_inverse', 'span_exact', 'unique_hole', 'hole_round_trip', 'read_step_bounds', 'clip_slice', 'slice_split',
                'piece_exact', 'sparse_read_exact', 'sparse_fault_exact', 'covers_bounds', 'run_search', 'seek_is_first',
                'no_seek_at_eof', 'no_match_exact', 'virtual_hole_exact', 'interior_by_index', 'full_prefix_shape',
                'reported_exact', 'reported_safe', 'common_eof', 'direct_eof', 'count_boundary', 'planner_bounds', 'planned_widths',
                'full_tail_admitted', 'staged_layout_recovers', 'one_slot_kind', 'edit_slice_bounds', 'full_slice_bounds',
                'grow_nth', 'patch_length', 'patch_nth', 'bytes_exact', 'staged_byte_at', 'retain_exact', 'hole_exact',
                'touched_write_allocates', 'partial_punch_allocated', 'stage_exact', 'shortcut_as_rebuild', 'check_coverage', 'union_ordinals',
                'pass_success', 'pass_reject', 'verified_before_persist', 'failed_preflight_no_write', 'preflight_admits_exactly',
                'prepared_appends', 'reservation_exact', 'spend_exact', 'admitted_suffix', 'byte_budget_exact', 'one_short_no_append', 'old_tail_free',
                'publication_metadata', 'rotation_upper', 'selected_file_generations', 'older_graph_unchanged', 'edit_cut_graph', 'file_ends_in_seal', 'confirmed_state',
                'entered_labels_trace', 'evidence_fenced', 'every_append_fenced', 'failed_allocator_no_labels', 'durable_images', 'ordinal_extent', 'prepared_slots', 'prepared_rebuilds', 'same_slot',
                'sequence_exact', 'indexed_rows', 'row_position', 'owned_row', 'cache_matches_wire', 'misplaced_header', 'FileMapWire.hole_fields', 'FileMapWire.data_tag',
                'slot_roundtrip', 'slot_width', 'rows_roundtrip', 'file_map_roundtrip', 'accepted_leaf_exact', 'ref_bytes_exact', 'unpack_exact', 'slot_bytes_exact',
                'decoded_rows_exact', 'reencode_accepted', 'no_wire_alias', 'streaming_form', 'scan_refines', 'read_count', 'stream_exact', 'stream_bytes_exact', 'Frame.verify_exact', 'Frame.member_read_exact', 'decode_span', 'accepted_widths',
                'recovered_shape', 'fetch_width', 'fetched_image', 'width_realize', 'observe_realize', 'try_exact', 'scan_refinement', 'range_exact',
                'logical_length', 'window_bounds', 'recovered_read', 'recovered_fault', 'direct_read', 'ref_later', 'prior_row', 'admits_slots', 'kept', 'row_facts', 'stages_facts',
                'staged_map_recovers', 'empty_not_sparse', 'staged_direct_recovers', 'fresh_contract', 'parsed_fits', 'reimport_slot',
                'imported_prior', 'live_ordinal', 'reedit_recovers', 'freeze_matches', 'freeze_leaf', 'address_cover', 'failed_load', 'old_payload', 'old_width', 'same_path',
                'slot_content', 'retained_read', 'materialized_bytes', 'whole_edit', 'read_edited_range', 'indirect_readback', 'direct_readback',
                'appended_image_read', 'bad_source_no_append', 'CrashFileView.root_edge_exact', 'CrashFileView.child_local',
                'CrashFileView.verify_local', 'CrashFileView.bytes_local', 'suffix_invisible', 'crash_range', 'selected_bad_child', 'crash_edit_bytes',
                'manifest_pair_roundtrip', 'split_manifest_exact', 'lookup_origin', 'catalog_origin', 'metadata_image', 'wrong_metadata_role',
                'rows_origin', 'selected_inode_origin', 'selected_prefix', 'old_name_and_bytes', 'RootCatalog.selected_catalog',
                'SelectedFile.last_view', 'stop_before_tip', 'bad_retained_refuses', 'no_previous_name', 'sector_named_read',
                'ImportScan.checked_import', 'ImportScan.admitted_available', 'ImportScan.same_as_full_read',
                'ImportExtent.seek_legal', 'ImportExtent.seek_holes', 'ImportExtent.dense_without_holes', 'ImportExtent.hard_error_refuses',
                'ImportExtent.data_position_refines', 'ImportExtent.hole_position_refines', 'ImportExtent.import_on_file', 'ImportExtent.torn_byte_preserved',
                'TakeoverBudget.plan_exact', 'TakeoverBudget.effects_iff', 'TakeoverBudget.scanned_permit', 'TakeoverBudget.revision_guard',
                'TakeoverReview.reviewed_exact', 'TakeoverReview.canonical_frontier', 'TakeoverReview.space_survives_review', 'TakeoverReview.skipped_safe', 'TakeoverGraph.reviewed_catalog', 'TakeoverGraph.every_rechecked',
                'TakeoverGraph.retained_failure', 'TakeoverGraph.allocator_and_graph', 'TakeoverReceipt.mirror_bytes', 'TakeoverReceipt.gathered',
                'CleanTakeover.tracks_all_writes', 'CleanTakeover.no_write_stable', 'CleanTakeover.same_owner_result',
                'CleanTakeover.failed_preparation', 'CleanTakeover.admission_is_review', 'CleanTakeover.raised_floor',
                'TakeoverGraph.view_exact', 'TakeoverReceipt.held_source', 'TakeoverReceipt.held_mirrors', 'RootImage.offsets_in_labels', 'RootImage.octets_exact', 'RootImage.slot_exact', 'RootImage.same_bytes', 'RootImage.read_mirrors', 'BarrierView.source', 'BarrierView.image_witnesses', 'BarrierView.graph', 'BarrierView.exact', 'BarrierView.wrong_digest', 'BarrierView.other_history', 'VolumeFlush.audit_exact', 'TakeoverReceipt.successor_later', 'TakeoverReceipt.owner_exact', 'TakeoverReceipt.owner_graph',
                'Frontier.root_allocator', 'Frontier.stage_exact', 'Frontier.frontier_exact', 'LiveGraph.safe_exact', 'LiveGraph.add_safe',
                'LiveGraph.scan_sound', 'generation_sound', 'generation_dead', 'never_resurrected', 'immutable_history', 'recovered_live',
                'interleaving_exact', 'children_exact', 'file_exact', 'extra_in', 'files_coverage', 'filesystem_coverage', 'visits_refine',
                'named_placement_allocated', 'enter_fetch', 'PoolTrace.collect_exact', 'PoolTrace.every_occurrence', 'PoolTrace.volume_exact',
                'PoolTrace.fold_concat', 'PoolTrace.stream_exact', 'PoolTrace.volume_rows_exact', 'PoolTrace.verify_all',
                'PoolTrace.selected_every_dataset', 'PoolTrace.unrelated_failure', 'Names.accepted_canonical', 'Names.leaf_inverse',
                'Names.ordered_directory', 'Names.no_duplicate_names', 'Inodes.enumerated', 'LinkedRows.pairs_exact',
                'LinkedRows.gate_exact', 'LinkedRows.decoded_fields', 'LinkedRows.ids_and_names', 'LinkedRows.linked_exact',
                'LinkedRows.lookup_total', 'LinkedRows.interleaved_rows', 'LinkedRows.writer_gate', 'LinkedRows.admitted_filesystem',
                'LinkedRows.selected_namespace', 'InodeWriter.equal_exact', 'InodeWriter.emit_exact', 'InodeWriter.typed_ref',
                'InodeWriter.produced_edge', 'InodeWriter.valid_roundtrip', 'InodeWriter.table_roundtrip', 'InodeWriter.any_bad_row_refuses',
                'Manifest.manifest_inverse', 'Manifest.unambiguous_edge', 'Manifest.distinct_children', 'Manifest.rendered_layout',
                'ManifestAppend.shared_decoder', 'ManifestAppend.pack_exact', 'ManifestAppend.pack_reads_inputs',
                'ManifestAppend.appended_tables', 'ManifestAppend.appended_lookup', 'CatalogWrite.typed_inverse', 'CatalogWrite.gate_exact',
                'CatalogWrite.checked_offsets', 'CatalogWrite.catalog_reads_inputs', 'CatalogWrite.selected_intended', 'CatalogWrite.pack_valid',
                'VolumeMapWrite.gate_exact', 'VolumeMapWrite.pack_exact', 'VolumeMapWrite.pack_recovers', 'VolumeMapWrite.source_lookup',
                'VolumeMapWrite.stale_source_refused', 'VolumeMapWrite.head_source', 'VolumeRange.indices', 'VolumeRange.piece_bounds', 'VolumeRange.piece_exact',
                'VolumeRange.bytes_after', 'VolumeRange.input_failure', 'VolumeRange.plan_succeeds', 'VolumeRange.sparse_after', 'VolumeRange.placement_readback', 'VolumeAppend.confirmed', 'VolumeAppend.receipt_exact',
                'VolumeAppend.prefix_unchanged', 'VolumeAppend.final_frames', 'VolumeAppend.appended_byte',
                'VolumeAppend.review_earlier', 'VolumeAppend.stage_passes_review', 'VolumePublication.suffix_before', 'VolumePublication.suffix_byte',
                'LiveVolumeRead.piece_exact', 'LiveVolumeRead.segment', 'LiveVolumeRead.range_exact', 'LiveVolumeRead.selected_bytes', 'LiveVolumeRead.range_fault', 'LiveVolumeRead.hole_bytes',
                'VolumeFlush.attached_exact', 'VolumeFlush.reply_exact', 'VolumeFlush.graph_receipt', 'VolumeFlush.failed_sync_no_stale',
                'FlushReceipt.versioned_exact', 'FlushReceipt.refused_exact', 'FlushReceipt.flushed_floor', 'FlushReceipt.raw_negative', 'FlushReceipt.raw_preserved', 'FlushReceipt.barrier_only_exact',
                'RenameKeep.admitted', 'RenameKeep.no_replace', 'RenameKeep.same_file', 'RenameKeep.unchanged', 'RenameKeep.confirmed', 'RenameKeep.wrong_alias', 'RenameKeep.acknowledged',
                'MoveReceipt.expected', 'MoveReceipt.bindings', 'MoveReceipt.refines_stage', 'MoveReceipt.found_none', 'MoveReceipt.inode_rows', 'MoveReceipt.eviction_exact', 'MoveReceipt.live_pins', 'MoveReceipt.read_exact', 'MoveReceipt.matching', 'MoveReceipt.stages', 'MoveReceipt.no_labels', 'MoveReceipt.acknowledged', 'MoveReceipt.peers',
                'Exchange.bound_key', 'Exchange.endpoints', 'Exchange.unaffected', 'Exchange.refines_stage', 'Exchange.same_edge', 'Exchange.cross', 'Exchange.checked', 'Exchange.no_labels', 'Exchange.acknowledged', 'Exchange.peers',
                'Unlink.missing', 'Unlink.retained', 'Unlink.detached', 'Unlink.last_pin', 'Unlink.stages', 'Unlink.no_labels', 'Unlink.acknowledged', 'Unlink.peers',
                'HardLink.added', 'HardLink.others', 'HardLink.lookup_bindings', 'HardLink.edge_same', 'HardLink.aliases', 'HardLink.checked', 'HardLink.invalid_no_labels', 'HardLink.acknowledged', 'HardLink.peers',
                'FileBirth.insertion', 'FileBirth.other_name', 'FileBirth.unchanged', 'FileBirth.resolved', 'FileBirth.checked', 'FileBirth.no_labels', 'FileBirth.acknowledged', 'FileBirth.other_rows', 'FileBirth.peers',
                'FileEditPreview.bound_file', 'FileEditPreview.roots_only', 'FileEditPreview.labels_require_scope', 'FileEditPreview.collateral_no_labels', 'FileEditPreview.labels_require_edit', 'FileEditPreview.invalid_file_no_labels',
                'FileEditScope.find_other', 'FileEditScope.compare_exact', 'FileEditScope.unchanged_ref', 'FileEditScope.checked_namespace', 'FileEditScope.other_datasets', 'FileEditScope.unchanged_read', 'FileEditScope.no_labels', 'FileEditScope.acknowledged',
                'FileEditAllocation.planner_agrees', 'FileEditAllocation.slot_at', 'FileEditAllocation.same_exact', 'FileEditAllocation.recovered_allocation', 'FileEditAllocation.seeks_and_charge', 'FileEditAllocation.acknowledged', 'FileEditAllocation.wrong_map_refuses',
                'FileEditBytes.bytes_exact', 'FileEditBytes.whole_range', 'FileEditBytes.checked_images', 'FileEditBytes.read_after_edit', 'FileEditBytes.acknowledged', 'FileEditBytes.different_bytes_refuse',
                'FileEditReceipt.observed_exact', 'FileEditReceipt.matching_edit', 'FileEditReceipt.recoverable_edit', 'FileEditReceipt.retained_during_edit', 'FileEditReceipt.refresh_iff', 'FileEditReceipt.failed_pins',
                'FileEditAdmission.named_inode', 'FileEditAdmission.selected_inode', 'FileEditAdmission.matches_exact', 'FileEditAdmission.authorised', 'FileEditAdmission.publish_exact', 'FileEditAdmission.bad_source_no_append',
                'LiveFileMap.map_exact', 'LiveFileMap.range_exact', 'LiveFileMap.seek_exact', 'LiveFileMap.damaged_map', 'LiveFileMap.hole_bytes',
                'AttachmentPin.ready_exact', 'AttachmentPin.corrupt_row', 'AttachmentPin.full_preserves', 'AttachmentPin.plan_fences_exact', 'AttachmentPin.scope_exact', 'AttachmentPin.inspect_exact', 'AttachmentPin.wrong_index', 'AttachmentPin.bad_index_fences', 'AttachmentPin.missing_preserves', 'AttachmentPin.selected', 'AttachmentPin.stale_token', 'AttachmentBarrier.acknowledged',
                'NamespaceBarrier.pin_exact', 'NamespaceBarrier.reuse_linked', 'NamespaceBarrier.reply_exact', 'NamespaceBarrier.recovered_barrier', 'NamespaceBarrier.lost_detached',
                'VolumeRootHealth.recovery_lifecycle', 'VolumeRootHealth.physical_lifecycle', 'VolumeRootHealth.failed_life_no_stage', 'VolumeRootHealth.both_roots', 'VolumeRootHealth.retained_direct',
                'ScopeProjection.projected_lookup', 'ScopeProjection.unchanged_lookup', 'ScopeProjection.insertion_lookup',
                'VolumePeers.same_envelopes', 'VolumePeers.same_graph', 'VolumePeers.peer_roots', 'VolumePeers.pool_scope',
                'VolumeWhole.outside_lookup', 'VolumeWhole.map_scope', 'VolumeWhole.outside_ordinals', 'VolumeWhole.whole_volume',
                'VolumeNeighbors.covers', 'VolumeNeighbors.bytes', 'VolumeNeighbors.missing_source', 'VolumeNeighbors.preview_neighbors', 'VolumeNeighbors.wrong_piece_refused', 'VolumeNeighbors.retained_neighbors',
                'VolumeAdmission.preview_before', 'VolumeAdmission.prepared_source', 'VolumeAdmission.no_start', 'VolumeAdmission.staged_past_frontier', 'VolumeAdmission.observed_source', 'VolumeAdmission.unchanged_observation', 'VolumeAdmission.unchanged_exact', 'VolumeAdmission.stage_exact',
                'VolumeReceipt.final_root', 'VolumeReceipt.written_range', 'VolumeReceipt.flush_authority', 'VolumeIoReply.integrity_refusal', 'VolumeIoReply.other_causes',
                'VolumePublication.agree_exact', 'VolumePublication.preview_catalog', 'VolumePublication.selected_updates', 'VolumePublication.selected_range', 'LabelReview.reviewed_cut', 'LabelReview.final_observations',
                'LabelReview.pair_exact', 'LabelReview.ack_iff', 'VolumeCut.retained', 'VolumeCut.exact_tip', 'VolumeCut.admitted_chain', 'VolumeCut.interrupted_range', 'GenesisScan.insert_perm', 'GenesisScan.ordered', 'GenesisScan.finish_retained',
                'GenesisScan.scan_retained', 'GenesisScan.genesis_cut', 'GenesisScan.second_cut', 'GenesisScan.ordinary_tip', 'RepairReview.choose_exact', 'RepairReview.only_destination_written',
                'RepairReview.cut_refines', 'RepairReview.interruption_keeps_tip', 'RepairReview.confirmed_exact', 'SelectedRepair.source_bytes',
                'SelectedRepair.ready_pair', 'SelectedRepair.repaired_pair', 'SelectedRepair.other_record_refused', 'RepairAuthority.ancestor_exact', 'RepairAuthority.overwrite_valid',
                'RepairAuthority.refines', 'RepairAuthority.issued_chain', 'RepairAuthority.repair_only_visited', 'PredecessorCut.predecessor_policy', 'PredecessorCut.verified_previous',
                'PredecessorCut.repair_available', 'PredecessorCut.rotate_available', 'PredecessorCut.without_primary_is_not_available']
    theorems += ['NamedReplace.whole_replacement', 'NamedReplace.named_image']
    theorems += ['NamedOpen.' + t for t in ('found_exact', 'missing_exact', 'refused_absent', 'pin_binding', 'issued_exact')]
    theorems += ['UnlinkAdmission.' + t for t in ('missing_exact', 'missing_is_absent', 'stage_exact', 'target_before_stage', 'bad_table', 'unreadable_victim')]
    theorems += ['LinkAdmission.' + t for t in ('missing_source', 'live_source', 'ready', 'has_alias', 'missing_exact', 'absent_even_if_occupied', 'absent_has_no_alias', 'occupied_exact', 'occupied_published', 'full_checked', 'staging_checked', 'unreadable_table', 'schedule_refines', 'measured_refusals')]
    theorems += ['CheckedRowVisit.' + t for t in ('complete_keys','wrong_keys','off_target','one_target','target_exact','absent_only_after_all','found_only_after_all','linked_selection')]
    theorems += ['VisitProgram.refines_visit', 'VisitProgram.operand']
    theorems += ['CreateCapacity.' + t for t in ('linked_count', 'verified_count', 'limits', 'full_iff_names')]
    theorems += ['CreateAdmission.' + t for t in ('refused_stutters', 'not_acknowledged', 'mirrored_names', 'collision_first', 'collision_published', 'bad_metadata', 'kept_exact', 'serial_refusal', 'reservation', 'issuance', 'gate_refines_prepare')]
    theorems += ['PinPlan.' + t for t in ('count_after_plan', 'drop_exact', 'sweep_planned', 'installed_rows', 'refused', 'acknowledged')]
    theorems += ['HeldRoot.has_exact','HeldRoot.mirrored_exact','HeldRoot.held_exact','HeldRoot.observed_exact','HeldRoot.genesis_exact','HeldRoot.successor_exact','HeldRoot.cursor_exact','HeldRoot.after_exact','TakeoverReceipt.held_successor']
    theorems += ['DirectoryStream.' + t for t in ('next_row', 'resume', 'past_end', 'word_clip', 'cookie_bounds', 'refused_first', 'empty_only_at_end', 'page_resumes')]
    theorems += ['OpenIssue.' + t for t in ('no_room_no_prepare', 'failed_prepare_no_issue', 'success_installs_once', 'preserves_session', 'final_retry')]
    theorems += ['FileEnd.' + t for t in ('wrong_slot_stutters', 'flush_keeps_handle', 'final_release', 'failure_not_a_retry', 'selects_file', 'other_slots_unchanged', 'invalid_keeps_table', 'selected_slot_exact')]
    theorems += ['AttrTarget.flagged_exact', 'AttrTarget.modern_requires_body', 'AttrTarget.legacy_node_only', 'AttrAdmission.bare_inspects', 'AttrAdmission.explicit_exact']
    theorems += ['Mountpoint.' + t for t in ('empty_subtree', 'empty_cannot_cover_member', 'enter_only_after_empty', 'preserves_listing_error')]
    theorems += ['MountStartup.' + t for t in ('success_exact', 'takeover_receipt', 'lifecycle_exact', 'startup_refused', 'stopped_writes_never_undo_takeover')]
    theorems += ['InitReply.' + t for t in ('announcement_exact', 'first_receipt', 'mount_success_after_reply')]
    theorems += ['SessionWait.' + t for t in ('settled', 'first_notice', 'true_timeout', 'exited_waiters', 'receipt_preserved', 'notify_exact', 'install_refines_store', 'announce_origin')]
    theorems += ['MountAdmission.' + t for t in ('choice_exact', 'rejected_no_open', 'open_exact', 'named_exact', 'mounted_exact')]
    theorems += ['RegularClaim.' + t for t in ('modes_refine', 'regular_exclusion', 'same_file_only', 'only_contention_is_busy', 'io_preserves_error', 'busy_stutters', 'failed_stutters')]
    (work / 'Audit.v').write_text('Require Import SourceRoot HeldBarrier BarrierView GenesisImage GenesisReceipt PublishedView DatasetAdmission RegularClaim MountAdmission SessionWait InitReply MountStartup Mountpoint AttrTarget AttrAdmission FileEnd OpenIssue DirectoryStream HeldRoot CreateCapacity CreateAdmission PinPlan ScopeProjection CheckedRowVisit VisitProgram LinkAdmission UnlinkAdmission Rename RenameRust RenameEffects LastLink PinSweep LookupRefs HandleSerial HandleSession PinRefresh FileKey FileRevision SparseRow SparseRead SparseSeek FileLength EditLayout EditBytes EditReuse EditPreflight EditReserve EditPublication EditFence EditRows FileMapWire FileMapCanonical RecoveredRead StagedMap EditReadback CrashFileView NamespacePath SelectedFile LiveGraph FilesystemTrace PoolTrace LinkedRows InodeWriter ManifestAppend CatalogWrite VolumeMapWrite VolumeRange VolumeAppend VolumePublication VolumeCut LabelReview GenesisScan SelectedRepair RepairReview RepairAuthority PredecessorCut ImportExtent ImportScan TakeoverBudget TakeoverReview TakeoverGraph TakeoverReceipt CleanTakeover VolumeReceipt VolumeIoReply FlushReceipt VolumeFlush LiveVolumeRead VolumeAdmission VolumeNeighbors VolumeWhole VolumePeers VolumeRootHealth NamespaceBarrier AttachmentPin AttachmentBarrier LiveFileMap FileEditAdmission FileEditReceipt FileEditBytes FileEditAllocation FileEditScope FileEditPreview FileBirth HardLink Unlink Exchange MoveReceipt RenameKeep RenameDispatch RenameGeneration EditExtent UnchangedEdit HeldFileEdit AttachmentObserve PinObservation DetachedPin RenameRefusal DirectoryObservation ReadOnlyDirectory ReadOnlyInode NamedOpen NamedReplace PinEditAdmission.\n' + ''.join(
        f'Print Assumptions {name}.\n' for name in theorems))
    audit = subprocess.check_output(['rocq', 'c', '-q', 'Audit.v'], cwd=work, text=True)
    if audit.splitlines() != ['Closed under the global context'] * len(theorems):
        raise SystemExit('unexpected proof assumptions:\n' + audit)
    # Strip only Rocq's display wrapper. Never translate or repair the payload.
    for rendered, artifact in [
        ('root-offsets.out', member / 'root/offsets.inc'),
        ('handle-scope.out', member / 'handle_scope.inc'),
        ('punch-end.out', member / 'punch_end.inc'),
        ('detached-gate.out', member / 'detached_gate.inc'),
        ('detached-install.out', member / 'detached_install.inc'),
        ('rename-generation.out', member / 'rename_generation.inc'),
        ('rename-policy.out', member / 'rename_policy.inc'), ('rename-edits.out', member / 'rename_edits.inc'),
        ('pool-catalog-walk.out', member / 'pool_catalog_walk.inc'), ('volume-walk.out', member / 'volume_walk.inc'),
        ('volume-io-reply.out', root / 'apps/tidefs-block-volume-adapter-daemon/src/canonical_volume_io.inc'),
        ('volume-append-batch.out', member / 'volume_append_batch.inc'), ('volume-range-ends.out', member / 'volume_range_ends.inc'), ('volume-range-piece.out', member / 'volume_range_piece.inc'), ('volume-range-plan.out', member / 'volume_range_plan.inc'),
        ('volume-map-pack.out', member / 'volume_map_pack.inc'), ('volume-map-source.out', member / 'volume_map_source.inc'),
        ('catalog-writer.out', member / 'catalog_writer.rs'), ('manifest-append.out', member / 'manifest_append.inc'), ('append-inode.out', member / 'append_inode.inc'), ('inode-root-ref.out', member / 'inode_root_ref.inc'),
        ('linked-inode-scan.out', member / 'linked_inode_scan.inc'), ('linked-inode-write.out', member / 'linked_inode_write.inc'),
        ('visit-frame.out', member / 'visit_frame.inc'), ('filesystem-walk.out', member / 'filesystem_walk.inc'),
        ('namespace-path.out', member / 'namespace_path.rs'), ('file-root-view.out', member / 'file_root_view.inc'), ('live-file-map.out', member / 'live_file_map.inc'), ('file-map-limit.out', member / 'file_map_limit.inc'), ('live-placement.out', member / 'live_placement.inc'), ('seal-root.out', member / 'seal_root.inc'), ('birth-publication.out', member / 'birth_publication.inc'), ('edit-publication.out', member / 'edit_publication.inc'),
        ('edit-charge.out', member / 'edit_charge.inc'), ('append-fits.out', member / 'append_fits.inc'),
        ('edit-row.out', member / 'edit_row.inc'), ('edit-checked-input.out', member / 'edit_preflight.inc'), ('edit-reuse.out', member / 'edit_reuse.inc'), ('edit-overlap.out', member / 'edit_overlap.inc'), ('edit-bytes.out', member / 'edit_bytes.inc'),
        ('file-edit-allocation.out', member / 'file_edit_allocation.inc'), ('file-allocation-match.out', member / 'file_allocation_match.inc'), ('file-allocation-charge.out', member / 'file_allocation_charge.inc'),
        ('file-edit-expected.out', member / 'file_edit_expected.inc'), ('edit-count.out', member / 'edit_count.inc'), ('edit-width.out', member / 'edit_width.inc'),
        ('staged-map.out', member / 'staged_map.inc'), ('edit-map.out', member / 'edit_map.inc'), ('file-length.out', member / 'file_length.inc'), ('sparse-seek.out', member / 'sparse_seek.inc'), ('recovered-read.out', member / 'recovered_read.inc'),
        ('chunk-select.out', member / 'chunk_select.inc'), ('chunk-span.out', member / 'chunk_span.inc'),
        ('hole-row.out', member / 'hole_row.inc'), ('file-revision.out', member / 'file_revision.inc'), ('file-key.out', member / 'file_key.inc'), ('pin-refresh.out', member / 'pin_refresh.inc'), ('handle-inspect.out', member / 'handle_inspect.inc'), ('handle-close.out', member / 'handle_close.inc'),
        ('handle-serial.out', member / 'handle_serial.inc'), ('last-link.out', member / 'last_link.inc'), ('pin-sweep.out', member / 'pin_sweep.inc'),
        ('open-issue.out', adapter / 'open_issue.inc'),
        ('attr-admission.out', adapter / 'attr_admission.inc'),
        ('directory-full.out', adapter / 'directory_full.inc'),
        ('directory-suffix.out', adapter / 'directory_suffix.inc'),
        ('pin-external.out', adapter / 'pin_external.inc'), ('lookup-update.out', adapter / 'lookup_update.inc'),
    ]:
        output = (work / rendered).read_text(encoding='ascii')
        expr = re.fullmatch(r'\s*=\s*"([^"]+)"\s*:\s*string\s*', output)
        if not expr:
            raise SystemExit('unexpected Rocq output; refusing to generate policy')
        expected = ('// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
                    '// Generated by proofs/local-namespace/check.py --write.\n'
                    + expr[1] + '\n').encode('ascii')
        if rendered == 'catalog-writer.out':
            expected = subprocess.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=expected, cwd=work)
        if args.write:
            artifact.write_bytes(expected)
        elif artifact.read_bytes() != expected:
            raise SystemExit(f'{artifact.name} differs from checked model')
    # The shared printers emit full modules, including license and final newline.
    for rendered, artifact in [('volume_row', member / 'volume_map_row.rs'), ('catalog_row', member / 'catalog_row.rs'), ('placement', member / 'leaf_placement.rs'), ('leaf_framing', member / 'leaf_framing.rs'),
                               ('frame_read', member / 'frame_read.rs'), ('frame_codec', root / 'crates/tidefs-canonical-frame/src/codec.rs')]:
        output = (work / (rendered + '.out')).read_text(encoding='ascii')
        expr = re.fullmatch(r'\s*=\s*"([^"]+\n)"\s*:\s*string\s*', output)
        if not expr:
            raise SystemExit('unexpected shared codec output')
        expected = expr[1].encode('ascii')
        if args.write:
            artifact.write_bytes(expected)
        elif artifact.read_bytes() != expected:
            raise SystemExit(f'{artifact.name} differs from shared codec')
    print(f'{len(theorems)} closed theorems; production namespace expressions match')
