#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Check descriptor admission rules against the Rust modules Cargo builds."""
import json
from pathlib import Path
import shutil
import subprocess as sp
import tempfile

here = Path(__file__).resolve().parent
root = here.parents[1]


def check(model, artifact, claims, dependencies=()):
    with tempfile.TemporaryDirectory() as work:
        units = [model] if artifact is None else [model, 'Emit' + model]
        for unit in [*dependencies, *units]:
            name = unit + '.v'
            shutil.copyfile(here / name, Path(work) / name)
            output = sp.check_output(['rocq', 'compile', '-q', name], cwd=work, text=True)
        sp.run(['rocq', 'check', '-silent', units[-1]], cwd=work, check=True)
        Path(work, 'Audit.v').write_text(f'Require Import {model}.\n' + ''.join(
            f'Print Assumptions {claim}.\n' for claim in claims))
        audit = sp.check_output(['rocq', 'compile', '-q', 'Audit.v'], cwd=work, text=True)
        if audit.splitlines() != ['Closed under the global context'] * len(claims):
            raise SystemExit(audit)
        if artifact is None:
            return
        raw = ''.join(json.loads(line) + '\n' for line in output.splitlines()).encode()
        generated = sp.check_output(['rustfmt', '--edition', '2021', '--emit', 'stdout'], input=raw, cwd=work)
        if generated != (root / artifact).read_bytes():
            raise SystemExit(f'{artifact} does not match {model}')


check('FlushDescriptor', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/flush_descriptor.rs',
      ('admitted_exact', 'range_precedes_address', 'dispatch_exact'))
check('DescriptorWindow', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_io/descriptor_window.rs',
      ('granted_exact', 'short_refused', 'read_tail_untouched'))
check('BlockProjection', 'apps/tidefs-block-volume-adapter-daemon/src/block_projection.rs',
      ('accepted', 'same_bytes', 'membership', 'round_trip', 'backing_span_exact'))
check('BackingWriteMode', 'apps/tidefs-block-volume-adapter-daemon/src/backing_write_check.rs',
      ('positioned_exact', 'barrier_exact', 'target_exact'))
check('KeepSize', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_io_uring/keep_size.rs',
      ('visible_exact', 'past_eof_no_write', 'visible_write_preserves_size'))
check('PositionalData', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_io_uring/positional_data.rs',
      ('positional_exact', 'positional_excludes_cursor', 'mutation_exact', 'fallback_piece_inside'))
check('BackingBatch', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_io_uring/batch.rs',
      ('admitted_exact', 'operation_and_range', 'blocking_exclusive', 'blocking_refusal_untouched',
       'live_tag_refuses', 'failed_push_untouched', 'queued_exact', 'queued_reaps_its_owner'))
check('BlockingRetirement', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_io_uring/retirement.rs',
      ('finish_receipt', 'discard_exact', 'return_requires_retirement', 'returning_trace'))
check('CompletionErrno', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/completion_errno.rs',
      ('raw_negative', 'raw_preserved', 'signed_bounds', 'signed_preserved', 'either_bounds',
       'either_raw', 'either_signed', 'raw_invalid', 'signed_invalid', 'either_invalid'))
check('BackingResult', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_io_uring/result.rs',
      ('bytes_exact', 'zero_only', 'failed_bounds', 'receipt_identity'), ('CompletionErrno',))
check('BackendReceipt', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/backend_receipt.rs',
      ('accepted_iff', 'bad_count_stops', 'wire_exact'))
check('RuntimeByteSpan', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/runtime_byte_span.rs',
      ('span_exact', 'exact_end', 'widened_fits', 'rejected_no_dispatch', 'projection_agrees',
       'empty_discard_exact', 'empty_discard_local', 'other_discard_delegates'), ('BlockProjection',))
check('DiagnosticArgs', 'apps/tidefs-block-volume-adapter-daemon/src/diagnostic_args/scan.rs',
      ('scan_sound', 'scan_exact'))
check('PollBudget', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_control_open/poll_budget.rs',
      ('bounded', 'live', 'idle_exact', 'interrupted_drains_without_counting',
       'completed_poll_exact', 'fatal_poll_exact'))
check('Ext4Smoke', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_control_open/ext4_steps.rs',
      ('pass_exact', 'readonly_steps', 'compare_required', 'writes_only_seed'), ('DeviceReceipt', 'AcceptanceReopen'))
check('CommandTail', 'apps/tidefs-block-volume-adapter-daemon/src/command_tail.rs',
      ('invokes_exact', 'extra_never_invokes'))
check('ResizeCommand', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/resize_command.rs',
      ('inline_resize', 'buffer_only_sets_zero'))
check('ResizeWitness', 'apps/tidefs-block-volume-adapter-daemon/src/ublk_control_open/resize_witness.rs',
      ('verified_exact', 'echo_is_not_observation', 'prefix_exact', 'unread_tail_refused'))
check('CapacityInventory', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/inventory_rule.rs',
      ('keep_exact', 'no_mixed_incarnation', 'unique_ids', 'retired_exact', 'refuses_partial', 'stable_failure'))
check('KernelCapacity', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/kernel_capacity.rs',
      ('aligned_exact', 'whole', 'total_fits', 'mib_exact', 'admits_exact'),
      ('BlockProjection', 'RuntimeByteSpan'))
check('ImageRange', 'apps/tidefs-block-volume-adapter-daemon/src/image_range.rs',
      ('applied_exactly', 'refusal_preserved', 'confirms_exact', 'only_new', 'epoch_receipt_exact', 'confirmed'))
check('ImageRead', 'apps/tidefs-block-volume-adapter-daemon/src/image_read.rs',
      ('valid_iff', 'complete_iff', 'refused_keeps', 'missing_is_not_zeros', 'exact_bytes',
       'bound_exact', 'no_partial', 'bound_refusal', 'bound_delivery'))
check('ImageWrite', 'apps/tidefs-block-volume-adapter-daemon/src/image_write.rs',
      ('admission_lowering', 'admitted_address', 'good_exact', 'wrong_unit', 'success',
       'no_flush_without_receipt', 'new_epoch_exact'), ('ImageRange',))
check('ImageBarrier', 'crates/tidefs-block-volume-adapter-core/src/image_barrier.rs',
      ('distinct_fields', 'disjoint_barriers', 'collected_exact', 'failed_sync_unchanged',
       'coverage_exact', 'clean_no_record'))
check('EpochRemainder', 'crates/tidefs-block-volume-adapter-core/src/epoch_remainder.rs',
      ('unchanged_exact', 'remainders_exact', 'lengths_partition'))
check('DrainGuard', 'crates/tidefs-block-volume-adapter-core/src/drain_guard.rs',
      ('common_block', 'distance_fits', 'needs_drain_exact', 'draining_all_unblocks', 'surviving_tail_blocks'))
check('ImageResize', 'crates/tidefs-block-volume-adapter-core/src/image_resize.rs',
      ('admit_exact', 'committed_count_only', 'backing_failure_preserves', 'Capacity.fits_exact', 'Capacity.issued_extent'))
check('FileResizeCommit', 'crates/tidefs-block-volume-adapter-core/src/file_resize_commit.rs',
      ('publish_iff', 'final_agreement', 'failure_preserves', 'no_early_publication', 'retry_after_failure'))
check('ResizePrepare', 'crates/tidefs-block-volume-adapter-core/src/resize_prepare.rs',
      ('live_exact', 'new_epoch_excludes_old', 'commit_consumes', 'refusal_preserves', 'append_exact'))
check('DeviceReceipt', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/fixed_receipt_rule.rs',
      ('owns_exact', 'issued_exact', 'opened_exact', 'no_reuse', 'closing_never_dispatches'))
check('Appearance', 'apps/tidefs-block-volume-adapter-daemon/src/appearance_rule.rs',
      ('report_exact',), ('DeviceReceipt',))
check('DeviceSlot', 'crates/tidefs-block-volume-adapter-ublk-control-runtime/src/device_slot.rs',
      ('admitted', 'zero_is_concrete', 'recovery_exact', 'publish_disjoint', 'two_live_disjoint'))
check('ServeSignal', 'apps/tidefs-block-volume-adapter-daemon/src/serve_signal.rs',
      ('hangup_no_effect', 'external_wake_no_effect', 'waiter_finish_only', 'shutdown_latches',
       'signal_trace_preserves_devices'))
check('QueueShape', 'apps/tidefs-block-volume-adapter-daemon/src/queue_shape.rs',
      ('default_range', 'explicit_exact', 'queue_setup_exact', 'admitted_slot_bounds'))
check('ServePreflight', 'apps/tidefs-block-volume-adapter-daemon/src/serve_preflight.rs',
      ('reject_no_effect', 'open_exactly_on_grant', 'ValueSlot.accepting_exact',
       'serve_independent_of_args', 'diagnostic_requests_only_flag'))
check('ImageCreate', 'crates/tidefs-block-volume-adapter-core/src/image_create.rs',
      ('publish_exact', 'visible_result', 'retry_preserves', 'late_collision'))
check('ImageLease', 'crates/tidefs-block-volume-adapter-core/src/image_lease.rs',
      ('writer_alone', 'reader_exact', 'acquired_safe', 'close_preserves', 'visible_needs_lease'),
      ('ImageMode', 'ImageCreate'))
check('ImageMode', 'crates/tidefs-block-volume-adapter-core/src/image_mode.rs',
      ('observer_only', 'effects_agree_with_open', 'reader_trace', 'reader_advertisement', 'writer_advertisement'))
check('BackingHandle', None, ('capture_live', 'retained', 'release_only_private'))
print('Checked descriptor shapes, backing ownership, byte ranges, and buffer-free batches, exclusive tags, blocking retirement, backing completion results, exact guest data counts, and guest error signs.')
