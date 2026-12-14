#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check flush outcomes and the Rust receipt code compiled by the ublk worker."""
from pathlib import Path
import re
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
artifact = here.parents[1] / 'apps/tidefs-block-volume-adapter-daemon/src/canonical_flush.inc'
with tempfile.TemporaryDirectory() as work:
    # Use the same typed selector that mount-admission checks against Rust.
    shutil.copyfile(here.parent / 'mount-admission/DatasetSelection.v', Path(work) / 'DatasetSelection.v')
    sp.run(['rocq', 'compile', '-q', 'DatasetSelection.v'], cwd=work, check=True)
    for unit in ('RetiredVolumeRead', 'RetiredNamespace', 'RetiredInventory', 'LiveCatalog', 'RetirementRecord', 'DescriptorRepair', 'RepairStatus', 'RetiredRepair', 'IdentityLabels', 'CreationReceipt', 'TakeoverBudget', 'TakeoverReceipt', 'RootPublication', 'PublishCopies', 'PairEvidence', 'RootSector', 'RootLink', 'RetainedChain', 'EmitPairEvidence', 'EmitRotation', 'ExpectedRoot', 'BlockAttach', 'InspectedDataset', 'MountCustody', 'NativeFileCustody', 'NativeGraphAdmission', 'WriteRoute', 'EmitWriteRoute', 'HeldBarrier', 'HeldMirrors', 'HeldPoolView', 'AllocatorSuffix', 'PriorSlot', 'LogicalBinding', 'GenesisStamp', 'FlushReceipt', 'EmitFlushReceipt', 'SharedFrame', 'VolumeMap', 'IntentWindow', 'RedoSeal'):
        name = unit + '.v'
        shutil.copyfile(here / name, Path(work) / name)
        source = sp.check_output(['rocq', 'compile', '-q', name], cwd=work, text=True)
        if unit == 'EmitWriteRoute':
            raw = ''.join(line[1:-1] + '\n' for line in source.splitlines()).encode()
            rust = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=work)
            if rust != (here.parents[1] / 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/write_route.rs').read_bytes():
                raise SystemExit('write route differs from checked rules')
    for unit in ('FileGrants','InspectedGrants'):
        name = unit + '.v'
        shutil.copyfile(here.parent / 'virtiofs-grants' / name, Path(work) / name)
        sp.run(['rocq','compile','-q',name],cwd=work,check=True)
    sp.run(['rocqchk', '-silent', 'RetiredRepair', 'RetiredVolumeRead', 'RetiredNamespace', 'RetiredInventory', 'LiveCatalog', 'RetirementRecord', 'DescriptorRepair', 'RepairStatus', 'RetiredRepair', 'IdentityLabels', 'MountCustody', 'NativeFileCustody', 'NativeGraphAdmission', 'InspectedGrants', 'HeldMirrors', 'HeldPoolView', 'AllocatorSuffix', 'PriorSlot', 'LogicalBinding', 'GenesisStamp', 'EmitFlushReceipt', 'EmitWriteRoute', 'InspectedDataset', 'BlockAttach', 'ExpectedRoot', 'EmitRotation', 'TakeoverBudget', 'CreationReceipt', 'TakeoverReceipt', 'RootSector', 'RootLink', 'RetainedChain', 'PublishCopies', 'EmitPairEvidence', 'VolumeMap', 'IntentWindow', 'RedoSeal'], cwd=work, check=True)
    claims = ('RetiredRepair.receipt_same', 'RetiredRepair.status_matches_verified_repair',
              'RetiredVolumeRead.exact_reader', 'RetiredVolumeRead.hole_exact', 'RetiredVolumeRead.data_exact',
              'RetiredVolumeRead.rowwise_catalog_exact', 'RetiredVolumeRead.flat_map_exact',
              'RetiredNamespace.exact_reader', 'RetiredNamespace.retired_never_exposed', 'RetiredNamespace.no_takeover',
              'RetiredInventory.witness_exact', 'RetiredInventory.carry_exact', 'RetiredInventory.no_invented_origin',
              'LiveCatalog.unchanged_exact', 'LiveCatalog.reports_prior_id', 'LiveCatalog.oldest_unconstrained',
              'RetirementRecord.shape_exact', 'RetirementRecord.record_exact',
              'RepairStatus.same_plan', 'RepairStatus.ordered_witness',
              'RepairStatus.report_blocks_iff', 'RepairStatus.report_count_exact', 'RepairStatus.repaired_status',
              'DescriptorRepair.copy_preserves', 'DescriptorRepair.split_no_plan', 'DescriptorRepair.replay', 'DescriptorRepair.receipt_exact',
              'DescriptorRepair.failure_counts_only_checked', 'DescriptorRepair.final_check_not_a_copy',
              'IdentityLabels.split_pair_exact', 'IdentityLabels.select_exact', 'IdentityLabels.discovery_binds_open', 'IdentityLabels.complete_only',
              'CreationReceipt.observation_exact', 'CreationReceipt.receipt_exact',
              'CreationReceipt.failure_names_only_takeover', 'CreationReceipt.confirmed_change_exact',
              'TakeoverBudget.rescue_slot_safe', 'TakeoverBudget.rescue_slot_complete',
              'TakeoverBudget.pack_bank_rescue_preserves_local_edges', 'TakeoverBudget.pack_bank_repair_before_reuse',
              'no_writer', 'authorized_exact', 'versioned_exact', 'refused_exact', 'flushed_floor',
              'barrier_only_exact', 'barrier_result_exact', 'barrier_trace', 'copy_only_for_data',
              'GenesisStamp.receipt_exact', 'GenesisStamp.missing_copy',
              'GenesisStamp.initialized_labels_exact', 'GenesisStamp.interrupted_zero_never_labels',
              'HeldMirrors.mirror_exact', 'HeldMirrors.tip_exact', 'HeldMirrors.no_extra_sync_exact', 'HeldMirrors.prior_exact', 'HeldMirrors.chain_exact', 'HeldMirrors.missing_prior',
              'HeldMirrors.redo_bodies_exact', 'HeldMirrors.damaged_retained_redo_refuses',
              'HeldMirrors.live_fold_sources_exact', 'HeldMirrors.live_fold_receipt_exact',
              'HeldMirrors.failed_live_fold_does_not_publish',
              'HeldMirrors.live_volume_source_needs_chain', 'HeldMirrors.cold_volume_source_uses_recovered_tip',
              'HeldBarrier.receipt_exact', 'HeldBarrier.failed_sync', 'HeldBarrier.failed_graph', 'HeldBarrier.failed_target',
              'RootPublication.torn_backup_requires_prior_primary',
              'MountCustody.missing_fuse_no_action', 'MountCustody.fuse_admits_exact',
              'MountCustody.host_admits_exact', 'MountCustody.reader_excludes_writer', 'MountCustody.stale_after_release',
              'NativeFileCustody.writer_excludes_native_pin', 'NativeFileCustody.native_pin_excludes_writer',
              'NativeFileCustody.second_pin_survives_first_release', 'NativeFileCustody.last_pin_release_reopens_writer',
              'NativeGraphAdmission.native_mixed_catalog_exact', 'NativeGraphAdmission.native_mixed_bad_neighbor_refuses',
              'NativeGraphAdmission.native_graph_exact', 'NativeGraphAdmission.any_retained_failure_refuses',
              'NativeGraphAdmission.native_clean_takeover_exact', 'NativeGraphAdmission.native_dirty_suffix_has_no_grant',
              'NativeGraphAdmission.native_fenced_cannot_ack', 'NativeGraphAdmission.native_ack_exact',
              'NativeGraphAdmission.native_namespace_sync_exact',
              'NativeGraphAdmission.native_write_receipt_exact',
              'NativeGraphAdmission.resize_retains_old_prefix', 'NativeGraphAdmission.resize_zero_extends',
              'NativeGraphAdmission.resize_ends_at_size',
              'NativeGraphAdmission.append_fits', 'NativeGraphAdmission.append_keeps_old',
              'NativeGraphAdmission.append_full_is_unchanged', 'NativeGraphAdmission.two_whole_appends',
              'NativeGraphAdmission.birth_exact', 'NativeGraphAdmission.birth_refuses_occupied',
              'NativeGraphAdmission.birth_requires_receipt',
              'NativeGraphAdmission.native_open_exact', 'NativeGraphAdmission.native_worker_returns_only_confirmed',
              'NativeGraphAdmission.native_replayable_never_downgrades',
              'NativeGraphAdmission.native_replayable_requires_full_custody_and_bytes',
              'NativeGraphAdmission.native_replayable_pending_intent_refuses',
              'NativeGraphAdmission.direct_mount_exact', 'NativeGraphAdmission.direct_mount_refusal_stays_refused',
              'InspectedDataset.socket_attempt_exact', 'InspectedDataset.stale_no_socket',
              'InspectedGrants.activation_exact', 'InspectedGrants.active_permits_exact', 'InspectedGrants.stale_inactive',
              'InspectedDataset.file_activation_exact', 'InspectedDataset.geometry_exact', 'InspectedDataset.reader_binding_exact', 'InspectedDataset.mount_exact',
              'BlockAttach.host_refusal_no_takeover', 'BlockAttach.stale_no_export', 'BlockAttach.visible_after_admitted_open', 'BlockAttach.failed_start_keeps_takeover',
              'ExpectedRoot.matches_exact', 'ExpectedRoot.admits_only_selected', 'ExpectedRoot.stale_no_takeover',
              'RootPublication.first_rotation', 'RootPublication.rotation_exact',
              'RootPublication.predecessor_repair_then_rotate',
              'RootPublication.unbarriered_double_tear_loses_witness',
              'RootPublication.unbarriered_primary_ahead_refused', 'TakeoverBudget.generation_exact',
              'TakeoverBudget.clock_program_exact', 'TakeoverBudget.room_exact', 'TakeoverBudget.budget_program_exact',
              'TakeoverBudget.fits_program_exact', 'TakeoverBudget.live_fits_exact', 'TakeoverBudget.recycled_room_exact', 'TakeoverReceipt.pairs_exact',
              'TakeoverReceipt.unverified_exact', 'TakeoverReceipt.opened_exact',
              'PriorSlot.admits_exact', 'PriorSlot.stale_prefix_refused',
              'AllocatorSuffix.suffix_exact', 'AllocatorSuffix.empty_only_at_end', 'AllocatorSuffix.one_row_exact',
              'HeldPoolView.view_exact', 'HeldPoolView.guard_before_graph',
              'PublishCopies.ack_exact', 'PublishCopies.backup_cut', 'PublishCopies.primary_cut',
              'RetainedChain.selected_exact', 'RetainedChain.broken_before_floor', 'RetainedChain.below_floor_exact',
              'RootLink.tree_exact', 'RootLink.link_exact', 'RootLink.unchanged_tree',
              'RootSector.compact_exact', 'RootSector.checked_body_exact', 'RootSector.mirror_bytes',
              'PairEvidence.unwitnessed_exact', 'PairEvidence.mirror_exact', 'PairEvidence.rotation_exact',
              'PairEvidence.accepted_pair_refines', 'PairEvidence.first_pair_cut', 'PairEvidence.second_pair_cut',
              'SharedFrame.no_lost_authentication', 'SharedFrame.conflicting_binding_refused',
              'SharedFrame.occupied_exact', 'SharedFrame.occupied_unchanged', 'SharedFrame.repeat_keeps_logical_binding',
              'SharedFrame.exact_image_authenticates', 'SharedFrame.reuse_requires_fresh_authentication', 'SharedFrame.verify_on_accept', 'SharedFrame.verification_exact', 'SharedFrame.first_failure', 'SharedFrame.repeat_skips_verification',
              'SharedFrame.retained_data_exact', 'SharedFrame.new_walk_requires_authentication',
              'SharedFrame.cached_digest_is_of_fresh_bytes', 'SharedFrame.digest_insert_preserves_valid',
              'VolumeMap.contained', 'VolumeMap.disjoint_same_level', 'VolumeMap.unchanged_range',
              'VolumeMap.native_overwrite_exact', 'VolumeMap.native_shared_parent_keeps_both',
              'VolumeMap.native_index_budget_covers_paths',
              'VolumeMap.runs_drop_shared', 'VolumeMap.native_checkpoint_grant_exact',
              'VolumeMap.native_checkpoint_suffix_safe', 'VolumeMap.native_checkpoint_two_paths',
              'VolumeMap.reserve_for_publication', 'VolumeMap.carry_disjoint',
              'IntentWindow.publication_receipt_exact', 'IntentWindow.failed_publication_keeps_acknowledged',
              'IntentWindow.publication_prefix_order', 'IntentWindow.reserve_window', 'IntentWindow.write_preserves_live_slots',
              'IntentWindow.restart_exact', 'IntentWindow.ack_survives',
              'IntentWindow.restart_after_checkpoint', 'IntentWindow.eligible_exact',
              'IntentWindow.live_overlay_exact', 'IntentWindow.live_overlay_refuses_before_visible',
              'IntentWindow.live_overlay_disjoint', 'IntentWindow.live_overlay_intersects',
              'RedoSeal.next_slot_disjoint', 'RedoSeal.exact_successor', 'RedoSeal.partial_copies_keep_prior',
              'RedoSeal.confirmed_survives', 'RedoSeal.either_matching_seal_suffices',
              'IntentWindow.blank_slot_is_allocation_independent', 'IntentWindow.fresh_slot_inside_intents',
              'IntentWindow.native_grant_reserves_prefix', 'IntentWindow.native_full_window_never_appends',
              'IntentWindow.native_admin_checkpoint_exact',
              'IntentWindow.native_admin_checkpoint_uncertain_never_retires',
              'IntentWindow.native_barrier_never_retires',
              'IntentWindow.native_checkpoint_keeps_order', 'IntentWindow.native_failed_checkpoint_keeps_visibility',
              'RedoSeal.seal_receipt_exact', 'RedoSeal.cut_after_backup_can_select_without_receipt',
              'RedoSeal.cut_inside_backup_preserves_prior', 'RedoSeal.ordered_cut_cannot_lose_body',
              'RedoSeal.no_fallback_past_lost_seal', 'RedoSeal.expired_seal_loss_is_outside_recovery',
              'RedoSeal.ignore_body_error_requires_expired_linked_pair',
              'RedoSeal.highest_body_error_checks_every_earlier',
              'IntentWindow.may_ack_exact', 'IntentWindow.no_record_after_gap',
              'IntentWindow.repair_requires_exact_mate', 'IntentWindow.repair_never_overwrites_source',
              'IntentWindow.replay_requires_confirmed_repair',
              'IntentWindow.within_window', 'IntentWindow.same_base_unique', 'IntentWindow.adjacent_window_distinct')
    audit = Path(work) / 'Audit.v'
    audit.write_text('Require Import RetiredRepair RetiredVolumeRead RetiredNamespace RetiredInventory LiveCatalog RetirementRecord DescriptorRepair RepairStatus IdentityLabels MountCustody NativeFileCustody NativeGraphAdmission InspectedGrants InspectedDataset BlockAttach ExpectedRoot FlushReceipt WriteRoute TakeoverBudget CreationReceipt TakeoverReceipt PairEvidence HeldMirrors HeldBarrier GenesisStamp RootSector RootLink RetainedChain PublishCopies HeldPoolView AllocatorSuffix PriorSlot SharedFrame VolumeMap IntentWindow RedoSeal.\n' + ''.join(f'Print Assumptions {c}.\n' for c in claims))
    checked = sp.check_output(['rocq', 'compile', '-q', audit.name], cwd=work, text=True)
    if checked.splitlines() != ['Closed under the global context'] * len(claims):
        raise SystemExit(checked)
    for name, unit in [('different-frame-image','SharedFrame'), ('match-intent-source','SharedFrame'), ('volume-map-touched','VolumeMap'), ('redo-slots','RedoSeal'), ('redo-offset','RedoSeal'), ('redo-retained-loss','RedoSeal'), ('intent-offset','IntentWindow'), ('intent-accept-slot','IntentWindow'), ('prior-slot','PriorSlot'), ('logical-binding','LogicalBinding'), ('append-suffix-len','AllocatorSuffix'), ('allocator-span-matches','AllocatorSuffix'), ('held-pool-view','HeldPoolView'), ('publish-copies','PublishCopies'), ('retained-chain','RetainedChain'), ('root-link','RootLink'), ('root-tree-follows','RootLink'), ('root-body-matches','RootSector'), ('genesis-stamp','GenesisStamp'), ('initialize-new-zeroes','GenesisStamp'), ('held-tip','HeldMirrors'), ('held-priors','HeldMirrors'), ('joined-barrier','HeldMirrors'), ('held-needs-sync','HeldMirrors'), ('volume-read-binding','RetiredVolumeRead'), ('retired-inventory','RetiredInventory'), ('live-catalog','LiveCatalog'), ('retirement-record','RetirementRecord'), ('repair-status','RepairStatus'), ('expected-root','ExpectedRoot'), ('retain-pair','EmitPairEvidence'), ('takeover-generation','TakeoverBudget'),
                       ('takeover-pairs','TakeoverReceipt'), ('takeover-budget','TakeoverBudget'), ('takeover-reuse','TakeoverBudget'),
                       ('takeover-pack-repair','TakeoverBudget'), ('append-fits','TakeoverBudget'), ('append-demand','TakeoverBudget'),
                       ('read-shared-frame','SharedFrame'), ('verify-shared-data','SharedFrame'), ('creation-receipt','CreationReceipt'),
                       ('held-redo-bodies', 'HeldMirrors'), ('volume-edit-source', 'HeldMirrors'),
                       ('intent-read-overlay', 'IntentWindow')]:
        output = Path(work, name + '.out').read_text()
        rendered = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', output)
        shared = ('RootSector', 'RootLink', 'RetainedChain', 'EmitPairEvidence', 'RedoSeal', 'IntentWindow')
        crate = 'tidefs-canonical-frame' if (unit in shared and name not in ('redo-retained-loss', 'intent-read-overlay')) or name in ('publish-copies', 'append-suffix-len') else 'tidefs-local-member'
        code = here.parents[1] / 'crates' / crate / 'src' / (name.replace('-', '_') + '.inc')
        header = ('// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
                  f'// Generated by proofs/local-root/{unit}.v.\n')
        if not rendered or code.read_text() != header + rendered[1] + '\n':
            raise SystemExit(f'{name} differs from checked rules')
    unit = 'VolumeHandleRetirement'
    name = unit + '.v'
    shutil.copyfile(here / name, Path(work) / name)
    checked = sp.check_output(['rocq', 'compile', '-q', '-output-directory', '.', name], cwd=work, text=True)
    if not checked.splitlines() or any(line != 'Closed under the global context' for line in checked.splitlines()):
        raise SystemExit(checked)
    header = ('// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
              f'// Generated by proofs/local-root/{unit}.v.\n')
    for rule, code_path in (
            ('named-raw-candidate', 'tidefs-pool-runtime/src/named_raw_candidate.inc'),
            ('named-raw-needs-path', 'tidefs-local-object-store/src/pool/named_raw_needs_path.inc'),
            ('named-raw-needs-ranges', 'tidefs-local-object-store/src/pool/named_raw_needs_ranges.inc'),
            ('named-pack-reopen', 'tidefs-local-object-store/src/pool/named_pack_reopen.inc'),
            ('named-pack-same-inode', 'tidefs-local-object-store/src/pool/named_pack_same_inode.inc'),
            ('named-pack-admission', 'tidefs-pool-runtime/src/named_pack_admission.inc'),
            ('named-pack-retire-root', 'tidefs-local-object-store/src/pool/named_pack_retire_root.inc'),
            ('named-pack-retire-credit', 'tidefs-local-object-store/src/pool/named_pack_retire_credit.inc'),
            ('named-pack-charge-raw-payload', 'tidefs-pool-runtime/src/named_pack_charge_raw_payload.inc'),
            ('named-pack-target-matches', 'tidefs-pool-runtime/src/named_pack_target_matches.inc'),
            ('named-pack-open-verify-span', 'tidefs-pool-runtime/src/named_pack_open_verify_span.inc'),
            ('named-pack-retained-slice', 'tidefs-pool-runtime/src/named_pack_retained_slice.inc'),
            ('named-pack-slice-identity', 'tidefs-pool-runtime/src/named_pack_slice_identity.inc'),
            ('named-pack-slice-fits', 'tidefs-pool-runtime/src/named_pack_slice_fits.inc'),
            ('named-pack-page-selected', 'tidefs-pool-runtime/src/named_pack_page_selected.inc'),
            ('named-pack-page-rank', 'tidefs-pool-runtime/src/named_pack_page_rank.inc'),
            ('named-pack-source-limit', 'tidefs-pool-runtime/src/named_pack_source_limit.inc'),
            ('named-pack-source-charge', 'tidefs-pool-runtime/src/named_pack_source_charge.inc'),
            ('named-pack-unnamed-capacity', 'tidefs-local-object-store/src/pool/named_pack_unnamed_capacity.inc'),
            ('named-pack-retry-unnamed-pressure', 'tidefs-pool-runtime/src/named_pack_retry_unnamed_pressure.inc'),
            ('named-pack-singleton-fits', 'tidefs-pool-runtime/src/named_pack_singleton_fits.inc'),
            ('named-pack-retarget-selected', 'tidefs-pool-runtime/src/named_pack_retarget_selected.inc'),
            ('named-pack-remember-coalescing', '../apps/tidefs-block-volume-adapter-daemon/src/storage_backend/named_pack_remember_coalescing.inc'),
            ('named-pack-coalescing-status', '../apps/tidefs-block-volume-adapter-daemon/src/storage_backend/named_pack_coalescing_status.inc'),
            ('named-pack-block-dependency', 'tidefs-pool-scan/src/named_pack_block_dependency.inc'),
            ('named-pack-graph-limit', 'tidefs-pool-scan/src/named_pack_graph_limit.inc'),
            ('named-pack-graph-charge', 'tidefs-pool-scan/src/named_pack_graph_charge.inc'),
            ('named-pack-graph-charge-roots', 'tidefs-pool-scan/src/named_pack_graph_charge_roots.inc'),
            ('named-pack-loop-source', 'tidefs-pool-scan/src/named_pack_loop_source.inc'),
            ('named-pack-known-filesystem', 'tidefs-pool-scan/src/named_pack_known_filesystem.inc'),
            ('named-pack-external-log-required', 'tidefs-pool-scan/src/named_pack_external_log_required.inc'),
            ('named-pack-ublk-dependency', 'tidefs-pool-scan/src/named_pack_ublk_dependency.inc'),
            ('named-pack-nbd-dependency', 'tidefs-pool-scan/src/named_pack_nbd_dependency.inc'),
            ('named-pack-iscsi-dependency', 'tidefs-pool-scan/src/named_pack_iscsi_dependency.inc'),
            ('named-pack-ram-dependency', 'tidefs-pool-scan/src/named_pack_ram_dependency.inc'),
            ('named-pack-null-block-major', 'tidefs-pool-scan/src/named_pack_null_block_major.inc'),
            ('named-pack-scsi-debug', 'tidefs-pool-scan/src/named_pack_scsi_debug.inc'),
            ('named-pack-ext4-barriers-on', 'tidefs-pool-scan/src/named_pack_ext4_barriers_on.inc'),
            ('named-pack-btrfs-barriers-on', 'tidefs-pool-scan/src/named_pack_btrfs_barriers_on.inc'),
            ('named-pack-dm-snapshot', 'tidefs-pool-scan/src/named_pack_dm_snapshot.inc'),
            ('named-pack-instance', '../apps/tidefs-block-volume-adapter-daemon/src/storage_backend/named_pack_instance.inc')):
        emitted = Path(work, rule + '.out').read_text()
        # Rocq prints literal double quotes doubled inside a string.
        rendered = re.fullmatch(r'\s*= "((?:[^"]|"")+)"(?:%string)?\s*:\s*string\s*', emitted)
        code = here.parents[1] / 'crates' / code_path
        if not rendered:
            raise SystemExit(f'{rule} did not emit a Rocq string')
        expression = rendered[1].replace('""', '"')
        named_header = header.removesuffix('.\n') + f' ({rule}).\n'
        if code.read_text() not in (header + expression + '\n', named_header + expression + '\n'):
            raise SystemExit(f'{rule} differs from checked rules')
    sole_link = re.fullmatch(r'\s*= "([^"]+)"(?:%string)?\s*:\s*string\s*',
                             Path(work, 'named-pack-unbound-link.out').read_text())
    pack_store = here.parents[1] / 'crates/tidefs-local-object-store/src/pool/sealed_pack.rs'
    source = pack_store.read_text()
    unbound = source.split('        if !bound {\n', 1)[1].split('            fs::unlinkat', 1)[0]
    order = re.fullmatch(r'\s*= "([^"]+)"(?:%string)?\s*:\s*string\s*',
                         Path(work, 'named-pack-link-order.out').read_text())
    if not order:
        raise SystemExit('missing named pack staging order')
    prepare = source.split('    fn prepare(&self, pool:', 1)[1].split('    fn retire(', 1)[0]
    for event in order[1].split('|'):
        _, separator, prepare = prepare.partition(event)
        if not separator:
            raise SystemExit(f'named pack staging order differs at {event}')
    if not sole_link or not unbound.lstrip().startswith('//') or sole_link[1] not in unbound:
        raise SystemExit('unbound named pack link check differs from checked rules')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'redo-publish.out').read_text())
    code = here.parents[1] / 'crates/tidefs-canonical-frame/src/redo_publish.inc'
    header = ('// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
              '// Generated by proofs/local-root/RedoSeal.v.\n')
    if not expression or code.read_text() != header + expression[1] + '\n':
        raise SystemExit('redo publication differs from checked ordering')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'verify-native-retained-data.out').read_text())
    header = ('// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
              '// Generated by proofs/local-root/SharedFrame.v.\n')
    code = here.parents[1] / 'crates/tidefs-canonical-frame/src/fs_graph/verify_native_retained_data.inc'
    if not expression or code.read_text() != header + expression[1] + '\n':
        raise SystemExit('native retained data verification differs from checked rules')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'native-clean-takeover.out').read_text())
    header = ('// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
              '// Generated by proofs/local-root/NativeGraphAdmission.v.\n')
    code = here.parents[1] / 'crates/tidefs-canonical-frame/src/fs_graph/native_clean_takeover.inc'
    if not expression or code.read_text() != header + expression[1] + '\n':
        raise SystemExit('native clean takeover differs from checked rules')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'native-namespace-sync.out').read_text())
    code = here.parents[1] / 'crates/tidefs-canonical-frame/src/fs_graph/native_namespace_sync.inc'
    if not expression or code.read_text() != header + expression[1] + '\n':
        raise SystemExit('native namespace sync differs from checked rules')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'native-resize-prefix.out').read_text())
    code = here.parents[1] / 'crates/tidefs-canonical-frame/src/fs_graph/native_resize_prefix.inc'
    if not expression or code.read_text() != header + expression[1] + '\n':
        raise SystemExit('native resize prefix differs from checked rules')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'native-write-count.out').read_text())
    code = here.parents[1] / 'crates/tidefs-kmod-posix-vfs/native_write_count.inc'
    if not expression or code.read_text() != header + expression[1] + '\n':
        raise SystemExit('native write count differs from checked rules')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'native-positioned-end.out').read_text())
    code = here.parents[1] / 'crates/tidefs-canonical-frame/src/fs_graph/native_positioned_end.inc'
    if not expression or code.read_text() != header + expression[1] + '\n':
        raise SystemExit('native positioned write end differs from checked rules')
    for rule in ('native-recover', 'native-suffix-step'):
        expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, rule + '.out').read_text())
        code = here.parents[1] / 'crates/tidefs-canonical-frame/src/fs_graph' / (rule.replace('-', '_') + '.inc')
        if not expression or code.read_text() != header + expression[1] + '\n':
            raise SystemExit(rule + ' differs from checked rules')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'fs-birth.out').read_text())
    code = here.parents[1] / 'crates/tidefs-canonical-frame/src/fs_birth.inc'
    if not expression or code.read_text() != header + expression[1] + '\n':
        raise SystemExit('filesystem birth differs from checked rules')
    expression = re.fullmatch(r'\s*= "([^"]+)"\s*:\s*string\s*', Path(work, 'canonical-flush.out').read_text())
    header = ('// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note\n'
              '// Generated by proofs/local-root/EmitFlushReceipt.v.\n')
    if not expression or artifact.read_text() != header + expression[1] + '\n':
        raise SystemExit('canonical writer flush differs from checked rules')
print('Checked retirement-aware descriptor repair, retirement-aware block reads, retirement-aware namespace selection, retired inventory, live catalog continuity, retirement record refusal, descriptor repair assessment and receipt, identity labels, flush receipt, generation floor, pool rotation, takeover repair, and FUA routing.')
