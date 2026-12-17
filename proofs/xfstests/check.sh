#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -eu
linux_mount=
controls_only=0
usage() { echo 'usage: check.sh [--guest-controls | --observe EMPTY_PRIVATE_DIRECTORY]' >&2; exit 2; }
case $# in
  0) root= ;;
  1) [ "$1" = --guest-controls ] || usage; controls_only=1 ;;
  2) [ "$1" = --observe ] || usage; root=$(cd "$2" && pwd -P); if [ "$(uname -s)" = Linux ]; then linux_mount=$root; fi ;;
  *) usage ;;
esac
src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
for control in test_inventory.py test_fuse_suite_stage.py test_fuse_request.py test_fuse_host_report.py test_fuse_mount_helper.py test_fuse_row_cleanup.py test_k7_pool_mount.py test_k7_disks.py test_k7_evidence_run.py test_row_witness_verdicts.py; do
  python3 -B "$src/$control"
done
[ "$controls_only" -eq 0 ] || exit 0
sh "$src/test_direct_read.sh"
sh "$src/test_direct_write.sh"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
if [ "$(uname -s)" = Linux ]; then
  cc -std=c11 -O2 -Wall -Wextra -Werror "$src/test_fiemap_class.c" -o "$work/check-fiemap-class"
  "$work/check-fiemap-class"
fi
cp "$src/fallocate_receipt.ml" "$src/zerorange_identity.c" "$src/zerorange_identity.h" "$src/test_zerorange_identity.c" "$work/"
cp "$src/FsStress.v" "$src/check_fsstress.ml" "$src/Collapse.v" "$src/check_collapse.ml" "$src/DirStress.v" "$src/check_dirstress.ml" "$src/DbRecords.v" "$src/check_dbrecords.ml" "$src/ExtentMap.v" "$src/check_extentmap.ml" "$src/ZeroRange.v" "$src/check_zerorange.ml" "$src/Nametest.v" "$src/NametestSchedule.v" "$src/check_nametest.ml" "$src/Permname.v" "$src/check_permname.ml" "$src/Symlinks.v" "$src/check_symlinks.ml" "$src/Atime.v" "$src/check_atime.ml" "$src/Links.v" "$src/Tmpfile.v" "$src/CopyChain.v" "$src/observe_copies.ml" "$src/RowRun.v" "$src/Extract.v" "$src/check_summary.ml" "$src/observe_links.ml" "$src/tmpfile_plan.ml" "$work/"
cp "$src/FillSpace.v" "$src/SparseTruncate.v" "$src/observe_truncate.ml" "$work/"
cp "$src/Rename.v" "$src/InodeFlags.v" "$src/observe_flags.ml" "$src/flags_syscall.c" "$src/observe_rename.ml" "$src/rename_syscall.c" "$work/"
cp "$src/Xattr.v" "$src/observe_xattr.ml" "$src/xattr_syscall.c" "$work/"
cp "$src/CwdStable.v" "$src/observe_cwd.ml" "$work/"
cp "$src/MmapTruncate.v" "$src/check_mmap_image.ml" "$src/MappedTime.v" "$src/check_mapped_time.ml" "$work/"
cp "$src/ByteRanges.v" "$src/check_byte_ranges.ml" "$work/"
cp "$src/DirRecovery.v" "$src/check_namespace.ml" "$work/"
cp "$src/AliasReplay.v" "$src/check_alias_replay.ml" "$work/"
cp "$src/CrashRanges.v" "$src/check_crash_ranges.ml" "$work/"
cp "$src/SyncRecovery.v" "$src/check_sync_recovery.ml" "$work/"
cp "$src/MetadataRecovery.v" "$src/check_metadata_recovery.ml" "$work/"
cp "$src/DataRecovery.v" "$src/check_data_recovery.ml" "$work/"
cp "$src/InsertRange.v" "$src/check_insert_range.ml" "$work/"
cp "$src/XattrRestore.v" "$src/check_xattr_restore.ml" "$work/"
cp "$src/ShiftRoundtrip.v" "$src/check_shift_roundtrip.ml" "$work/"
cp "$src/NestedReplay.v" "$src/check_nested_replay.ml" "$work/"
cp "$src/MountControl.v" "$src/check_mount_control.ml" "$src/AppendReserve.v" "$src/check_append_reserve.ml" "$src/XattrDirsync.v" "$src/check_xattr_dirsync.ml" "$work/"
cp "$src/ExtentAccounting.v" "$src/SparseRace.v" "$src/check_sparse_race.ml" "$src/MemberRead.v" "$src/check_member_read.ml" "$work/"
cp "$src/AclCount.v" "$work/"
cp "$src/SnapshotOverflow.v" "$src/check_snapshot_overflow.ml" "$work/"
cd "$work"
rocq c -q Permname.v
rocq c -q Symlinks.v
rocq c -q Atime.v
rocq c -q Links.v
rocq c -q Nametest.v
rocq c -q NametestSchedule.v
rocq c -q ZeroRange.v
rocq c -q ExtentMap.v
rocq c -q DbRecords.v
rocq c -q DirStress.v
rocq c -q FsStress.v
rocq c -q Collapse.v
rocq c -q Tmpfile.v
rocq c -q RowRun.v
rocq c -q CopyChain.v
rocq c -q SparseTruncate.v
rocq c -q FillSpace.v
rocq c -q Rename.v
rocq c -q InodeFlags.v
rocq c -q Xattr.v
rocq c -q CwdStable.v
rocq c -q MmapTruncate.v
rocq c -q MappedTime.v
rocq c -q ByteRanges.v
rocq c -q DirRecovery.v
rocq c -q AliasReplay.v
rocq c -q CrashRanges.v
rocq c -q SyncRecovery.v
rocq c -q MetadataRecovery.v
rocq c -q DataRecovery.v
rocq c -q InsertRange.v
rocq c -q XattrRestore.v
rocq c -q ShiftRoundtrip.v
rocq c -q NestedReplay.v
rocq c -q MountControl.v
rocq c -q AppendReserve.v
rocq c -q XattrDirsync.v
rocq c -q ExtentAccounting.v
rocq c -q SparseRace.v
rocq c -q MemberRead.v
rocq c -q SnapshotOverflow.v
rocq c -q AclCount.v
rocqchk -silent -o Links Tmpfile RowRun CopyChain Atime Symlinks Permname Nametest NametestSchedule ZeroRange ExtentMap DbRecords DirStress FsStress Collapse SparseTruncate FillSpace Rename InodeFlags Xattr CwdStable MmapTruncate MappedTime ByteRanges DirRecovery AliasReplay CrashRanges SyncRecovery MetadataRecovery DataRecovery InsertRange XattrRestore ShiftRoundtrip NestedReplay MountControl AppendReserve XattrDirsync ExtentAccounting SparseRace MemberRead SnapshotOverflow AclCount > audit 2>&1 || { cat audit >&2; exit 1; }
grep -Fq "* Axioms: <none>" audit && [ "$(grep -c ": <none>$" audit)" -eq 4 ] || { cat audit >&2; exit 1; }
rocq c -q Extract.v
ocamlopt -o check-snapshot-overflow snapshot_overflow.mli snapshot_overflow.ml check_snapshot_overflow.ml
./check-snapshot-overflow
ocamlopt -o check-mapped-time mapped_time.mli mapped_time.ml check_mapped_time.ml
./check-mapped-time
ocamlopt -o check-sparse-race sparse_race.mli sparse_race.ml check_sparse_race.ml
./check-sparse-race
ocamlopt -o check-member-read member_read.mli member_read.ml check_member_read.ml
./check-member-read
ocamlopt -o check-mmap-image mmap_image.mli mmap_image.ml check_mmap_image.ml
python3 "$src/test_mmap_image.py" ./check-mmap-image
ocamlopt -o check-byte-ranges byte_range_image.mli byte_range_image.ml check_byte_ranges.ml
python3 -B "$src/test_byte_ranges.py" ./check-byte-ranges
ocamlopt -o check-namespace namespace_oracle.mli namespace_oracle.ml check_namespace.ml
./check-namespace
ocamlopt -o check-alias-replay alias_replay.mli alias_replay.ml check_alias_replay.ml
./check-alias-replay
ocamlopt -o check-crash-ranges crash_ranges.mli crash_ranges.ml check_crash_ranges.ml
./check-crash-ranges
ocamlopt -o check-sync-recovery sync_recovery.mli sync_recovery.ml check_sync_recovery.ml
./check-sync-recovery
ocamlopt -o check-metadata-recovery metadata_recovery.mli metadata_recovery.ml check_metadata_recovery.ml
./check-metadata-recovery </dev/null
ocamlopt -o check-data-recovery data_recovery.mli data_recovery.ml check_data_recovery.ml
python3 -B "$src/test_data_recovery.py" ./check-data-recovery
ocamlopt -o check-insert-range insert_range.mli insert_range.ml check_insert_range.ml
python3 -B "$src/test_insert_range.py" ./check-insert-range
ocamlopt -o check-xattr-restore xattr_restore.mli xattr_restore.ml check_xattr_restore.ml
python3 -B "$src/test_xattr_restore.py" ./check-xattr-restore
ocamlopt -o check-shift-roundtrip shift_roundtrip.mli shift_roundtrip.ml check_shift_roundtrip.ml
python3 -B "$src/test_shift_roundtrip.py" ./check-shift-roundtrip
ocamlopt -o check-nested-replay nested_replay.mli nested_replay.ml check_nested_replay.ml
python3 -B "$src/test_nested_replay.py" ./check-nested-replay
ocamlopt -o check-mount-control mount_control.mli mount_control.ml check_mount_control.ml
./check-mount-control
ocamlopt -o check-append-reserve append_reserve.mli append_reserve.ml check_append_reserve.ml
./check-append-reserve
ocamlopt -o check-xattr-dirsync xattr_dirsync.mli xattr_dirsync.ml check_xattr_dirsync.ml
./check-xattr-dirsync
cp "$src/compare_extraction.ml" .
ocamlc -I +compiler-libs -o compare-extraction ocamlcommon.cma compare_extraction.ml
sh "$src/test_extraction_comparison.sh" ./compare-extraction
./compare-extraction "$src/atime_oracle.ml" atime_oracle.ml
ocamlopt -o tidefs-check-atime atime_oracle.mli atime_oracle.ml check_atime.ml
python3 "$src/test_atime.py" ./tidefs-check-atime
ocamlc -I +unix -o check-summary unix.cma row_run.mli row_run.ml check_summary.ml
./check-summary "$src/../../scripts/xfstests-single-pass.awk"
awk -f "$src/../../scripts/xfstests-guest-rows.awk" serial.log > actual.tsv
LC_ALL=C sort actual.tsv > sorted.tsv
diff -u expected.tsv sorted.tsv
ocamlc -o plan tmpfile.mli tmpfile.ml tmpfile_plan.ml
./plan > tmpfile.trace
diff -u "$src/tmpfile.trace" tmpfile.trace
echo "Rocq checked timestamp, link, copy-chain, tmpfile and row-result models; extracted plan and summary checks matched"
./compare-extraction "$src/oracle.ml" oracle.ml
./compare-extraction "$src/copy_chain.ml" copy_chain.ml
python3 "$src/test_companion.py" "$src/../../scripts/xfstests-companion"
ocamlc -I +unix -o observe-links unix.cma oracle.mli oracle.ml observe_links.ml
if [ -z "$root" ]; then mkdir control; root=$PWD/control; fi
./observe-links "$root"
ocamlc -I +unix -o observe-copies unix.cma copy_chain.mli copy_chain.ml observe_copies.ml
sh "$src/test_copy_verdict.sh" ./observe-copies
./observe-copies "$root"
if [ -n "$linux_mount" ]; then
  python3 "$src/observe_tmpfile.py" "$root"
  python3 -B "$src/test_tmpfile_links.py" "$root"
fi
./compare-extraction "$src/symlink_oracle.ml" symlink_oracle.ml
ocamlopt -I +unix -o tidefs-check-symlinks unix.cmxa symlink_oracle.mli symlink_oracle.ml check_symlinks.ml
python3 "$src/test_symlinks.py" ./tidefs-check-symlinks "$root"
./compare-extraction "$src/permname_oracle.ml" permname_oracle.ml
ocamlopt -I +unix -o tidefs-check-permname unix.cmxa permname_oracle.mli permname_oracle.ml check_permname.ml
python3 "$src/test_permname.py" ./tidefs-check-permname "$root"
./compare-extraction "$src/nametest_oracle.ml" nametest_oracle.ml
ocamlopt -o tidefs-check-nametest nametest_oracle.mli nametest_oracle.ml check_nametest.ml
python3 "$src/test_nametest.py" ./tidefs-check-nametest
./compare-extraction "$src/zerorange_oracle.ml" zerorange_oracle.ml
cc -o test-zerorange-identity test_zerorange_identity.c
./test-zerorange-identity
ocamlopt -I +unix -o tidefs-check-zerorange unix.cmxa zerorange_identity.c fallocate_receipt.ml zerorange_oracle.mli zerorange_oracle.ml check_zerorange.ml
if [ -n "$linux_mount" ]; then
  python3 "$src/test_zerorange.py" ./tidefs-check-zerorange "$linux_mount"
else
  python3 "$src/test_zerorange.py" ./tidefs-check-zerorange
fi
./compare-extraction "$src/extentmap_oracle.ml" extentmap_oracle.ml
ocamlopt -o tidefs-check-extentmap extentmap_oracle.mli extentmap_oracle.ml check_extentmap.ml
python3 "$src/test_extentmap.py" ./tidefs-check-extentmap
./compare-extraction "$src/dbrecords_oracle.ml" dbrecords_oracle.ml
ocamlopt -o tidefs-check-dbrecords dbrecords_oracle.mli dbrecords_oracle.ml check_dbrecords.ml
python3 "$src/test_dbrecords.py" ./tidefs-check-dbrecords
./compare-extraction "$src/dirstress_oracle.ml" dirstress_oracle.ml
ocamlopt -o tidefs-check-dirstress dirstress_oracle.mli dirstress_oracle.ml check_dirstress.ml
python3 "$src/test_dirstress.py" ./tidefs-check-dirstress
./compare-extraction "$src/collapse_oracle.ml" collapse_oracle.ml
ocamlopt -I +unix -o tidefs-check-collapse unix.cmxa fallocate_receipt.ml collapse_oracle.mli collapse_oracle.ml check_collapse.ml
python3 "$src/test_collapse.py" ./tidefs-check-collapse
./compare-extraction "$src/fsstress_oracle.ml" fsstress_oracle.ml
ocamlopt -o tidefs-check-fsstress fsstress_oracle.mli fsstress_oracle.ml check_fsstress.ml
python3 "$src/test_fsstress.py" ./tidefs-check-fsstress

ocamlopt -I +unix -o observe-truncate unix.cmxa sparse_truncate.mli sparse_truncate.ml observe_truncate.ml
if [ -n "$root" ]; then
  ./observe-truncate "$root"
else
  mkdir truncate-control
  ./observe-truncate truncate-control
fi

if [ "$(uname -s)" = Linux ]; then
  ocamlopt -ccopt '-std=c11 -Wall -Wextra -Werror' -c rename_syscall.c
  ocamlopt -I +unix -o observe-rename unix.cmxa rename_syscall.o rename_oracle.mli rename_oracle.ml observe_rename.ml
  ocamlopt -ccopt '-std=c11 -Wall -Wextra -Werror' -c flags_syscall.c
  ocamlopt -I +unix -o observe-flags unix.cmxa flags_syscall.o inode_flags.mli inode_flags.ml observe_flags.ml
  ./observe-rename --project 078 > whiteout-projection
  test "$(wc -l < whiteout-projection)" -eq 51
  test "$(grep -c -- ' -> char/' whiteout-projection)" -eq 20
  ./observe-flags --self-test
  ocamlopt -ccopt '-std=c11 -Wall -Wextra -Werror' -c xattr_syscall.c
  ocamlopt -I +unix -o observe-xattr unix.cmxa xattr_syscall.o xattr_oracle.mli xattr_oracle.ml observe_xattr.ml
  ocamlopt -I +unix -o observe-cwd unix.cmxa cwd_oracle.mli cwd_oracle.ml observe_cwd.ml
  for observer in rename xattr cwd; do
    control="${linux_mount:-.}/$observer-control"
    mkdir "$control"
    "./observe-$observer" "$control"
    rmdir "$control"
  done
fi
