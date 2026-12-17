(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Extraction ExtrOcamlBasic ExtrOcamlNatInt.
Require Import Links.
Set Extraction Output Directory ".".

Extraction "oracle.ml" step by_name links.
Require Import Tmpfile.
Extraction "tmpfile.ml" Tmpfile.run Tmpfile.row.
Require Import RowRun.
Extraction "row_run.ml" RowRun.summary RowRun.accepts RowRun.accepts_skip RowRun.accepts_failure RowRun.reported.
Require Import CopyChain.
Extraction "copy_chain.ml" CopyChain.extend CopyChain.finish CopyChain.image CopyChain.next_tail.
Require Import Atime.
Extraction "atime_oracle.ml" Atime.on_scratch Atime.matched_under_no_ro.
Require Import Symlinks.
Extraction "symlink_oracle.ml" Symlinks.layout Symlinks.query Symlinks.accepts.
Require Import Permname.
Extraction "permname_oracle.ml" Permname.files_row.
Require Import Nametest NametestSchedule.
Extraction "nametest_oracle.ml" Nametest.advance Nametest.zero Nametest.bump
  NametestSchedule.same_report NametestSchedule.model_event
  NametestSchedule.mark_live NametestSchedule.cleanup_targets.
Require Import ZeroRange.
Extraction "zerorange_oracle.ml" ZeroRange.plan ZeroRange.fixture ZeroRange.zero ZeroRange.accepts.
Require Import ExtentMap.
Extraction "extentmap_oracle.ml" ExtentMap.sector_plan ExtentMap.accepts.
Require Import DbRecords.
Extraction "dbrecords_oracle.ml" DbRecords.insert DbRecords.read_ok DbRecords.order DbRecords.slot.
Require Import DirStress.
Extraction "dirstress_oracle.ml" DirStress.row DirStress.accepts.
Require Import Collapse.
Extraction "collapse_oracle.ml" Collapse.plan Collapse.tag Collapse.expected Collapse.matches.
Require Import FsStress.
Extraction "fsstress_oracle.ml" FsStress.row FsStress.accepts.
Require Import SparseTruncate.
Extraction "sparse_truncate.ml" SparseTruncate.empty SparseTruncate.eof
  SparseTruncate.step SparseTruncate.match_byte.
Require Rename.
Extraction "rename_oracle.ml" Rename.schedule Rename.step Rename.whiteout_step.
Require Xattr.
Extraction "xattr_oracle.ml" Xattr.snapshots Xattr.replace_images.
From Stdlib Require Import ExtrOcamlNativeString.
Require CwdStable.
Extraction "cwd_oracle.ml" CwdStable.accepts.
Require MmapTruncate.
Extraction "mmap_image.ml" MmapTruncate.expected SparseTruncate.read.
Require ByteRanges.
Extraction "byte_range_image.ml" ByteRanges.expected SparseTruncate.read.
Require DirRecovery.
Extraction "namespace_oracle.ml" DirRecovery.accept Rename.accepts_held_replace
  DirRecovery.accept_survivor Xattr.accept_reads.
Require AliasReplay.
Extraction "alias_replay.ml" AliasReplay.plan AliasReplay.keys AliasReplay.expected AliasReplay.accepts.
Require CrashRanges.
Extraction "crash_ranges.ml" CrashRanges.no_foreign_bytes CrashRanges.range_image
  CrashRanges.covered CrashRanges.durable_dense SparseTruncate.read.
Require SyncRecovery.
Extraction "sync_recovery.ml" SyncRecovery.optional_extent SyncRecovery.required_extent
  SyncRecovery.pattern_bytes SyncRecovery.volume_receipt.
Require MetadataRecovery.
Extraction "metadata_recovery.ml" MetadataRecovery.accept_hundred MetadataRecovery.accept_acls
  MetadataRecovery.accept_listing MetadataRecovery.accept_empty_cleanup
  MetadataRecovery.inherited_copy_acl MetadataRecovery.copy_default_acl
  MetadataRecovery.zero_truncate_accepts.
Require DataRecovery.
Extraction "data_recovery.ml" DataRecovery.expected DataRecovery.regrowth_fixture DataRecovery.image_at.
Require InsertRange.
Extraction "insert_range.ml" InsertRange.schedule InsertRange.attempt.
Require XattrRestore.
Extraction "xattr_restore.ml" XattrRestore.fixture XattrRestore.steps XattrRestore.snapshots
  XattrRestore.final_inode XattrRestore.view XattrRestore.tree XattrRestore.rebuilt.
Require ShiftRoundtrip.
Extraction "shift_roundtrip.ml" ShiftRoundtrip.original ShiftRoundtrip.schedule
  ShiftRoundtrip.observations ShiftRoundtrip.acceptable_extents.
Require NestedReplay.
Extraction "nested_replay.ml" NestedReplay.images_065 NestedReplay.payload_065 NestedReplay.images_066.
Require MountControl.
Extraction "mount_control.ml" MountControl.classify_lookup MountControl.mount_control
  MountControl.cycles MountControl.observe.
From Stdlib Require Import ExtrOcamlZInt.
Require AppendReserve.
Extraction "append_reserve.ml" AppendReserve.writer_counts AppendReserve.sequence_from
  AppendReserve.eof_stages AppendReserve.bytes_071.
Require XattrDirsync.
Extraction "xattr_dirsync.ml" XattrDirsync.expected_073 XattrDirsync.expected_eof_073.
Require SparseRace.
Extraction "sparse_race.ml" SparseRace.accepts_size SparseRace.fstest_eof SparseRace.fstest_block.
Require MemberRead.
Extraction "member_read.ml" MemberRead.verdict MemberRead.expected.
Require InodeFlags.
Extraction "inode_flags.ml" InodeFlags.step.
Require MappedTime.
Extraction "mapped_time.ml" MappedTime.eligibility.
Require SnapshotOverflow.
Extraction "snapshot_overflow.ml" SnapshotOverflow.write SnapshotOverflow.read SnapshotOverflow.accepts.
