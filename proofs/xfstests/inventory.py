#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
"""Inventory the TideFS xfstests pin; static admission is not a runtime verdict."""

import argparse
import csv
from pathlib import Path
import re
import subprocess as sp
import sys


PIN = "33144e0693b5d70c81e5cf142d02e5e6dd7bd5ce"
HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
ROW_NAME = r"[0-9]{3}[a-zA-Z0-9-]*"
SCOREBOARD_EXCLUSIONS = Path("scripts/tidefs-xfstests-exclude")
MODELS = {
    "generic/001": "CopyChain.v",
    "generic/002": "Links.v",
    "generic/003": "Atime.v",
    "generic/004": "Tmpfile.v",
    "generic/005": "Symlinks.v",
    "generic/006": "Permname.v",
    "generic/007": "Nametest.v,NametestSchedule.v",
    "generic/008": "ZeroRange.v",
    "generic/009": "ExtentMap.v",
    "generic/010": "DbRecords.v",
    "generic/011": "DirStress.v",
    "generic/012": "Collapse.v",
    "generic/013": "FsStress.v",
    "generic/014": "SparseTruncate.v",
    "generic/015": "FillSpace.v",
    "generic/016": "Collapse.v",
    "generic/020": "Xattr.v",
    "generic/021": "Collapse.v",
    "generic/022": "Collapse.v",
    "generic/023": "Rename.v",
    "generic/024": "Rename.v",
    "generic/025": "Rename.v",
    "generic/026": "AclCount.v",
    "generic/028": "CwdStable.v",
    "generic/029": "MmapTruncate.v",
    "generic/030": "MmapTruncate.v",
    "generic/031": "ByteRanges.v",
    "generic/033": "ByteRanges.v",
    "generic/034": "DirRecovery.v",
    "generic/035": "Rename.v",
    "generic/037": "Xattr.v",
    "generic/039": "DirRecovery.v,Links.v",
    "generic/040": "AliasReplay.v",
    "generic/041": "AliasReplay.v",
    "generic/042": "CrashRanges.v",
    "generic/043": "CrashRanges.v",
    "generic/044": "CrashRanges.v",
    "generic/045": "CrashRanges.v",
    "generic/046": "SyncRecovery.v",
    "generic/047": "SyncRecovery.v",
    "generic/048": "SyncRecovery.v",
    "generic/049": "SyncRecovery.v",
    "generic/050": "MetadataRecovery.v",
    "generic/051": "MetadataRecovery.v",
    "generic/052": "MetadataRecovery.v",
    "generic/053": "MetadataRecovery.v",
    "generic/054": "MetadataRecovery.v",
    "generic/055": "MetadataRecovery.v",
    "generic/056": "DataRecovery.v",
    "generic/057": "DataRecovery.v",
    "generic/058": "InsertRange.v",
    "generic/059": "DataRecovery.v",
    "generic/060": "InsertRange.v",
    "generic/061": "InsertRange.v",
    "generic/062": "XattrRestore.v",
    "generic/063": "InsertRange.v",
    "generic/064": "ShiftRoundtrip.v",
    "generic/065": "NestedReplay.v",
    "generic/066": "NestedReplay.v",
    "generic/067": "MountControl.v",
    "generic/068": "MountControl.v",
    "generic/069": "AppendReserve.v",
    "generic/070": "XattrDirsync.v",
    "generic/071": "AppendReserve.v",
    "generic/072": "SparseRace.v",
    "generic/073": "XattrDirsync.v",
    "generic/074": "SparseRace.v",
    "generic/075": "ExtentAccounting.v",
    "generic/076": "MemberRead.v",
    "generic/077": "MetadataRecovery.v",
    "generic/078": "Rename.v",
    "generic/079": "InodeFlags.v",
    "generic/080": "MappedTime.v",
    "generic/081": "SnapshotOverflow.v",
    "generic/087": "Atime.v",
    "generic/090": "DataRecovery.v",
    "generic/097": "Xattr.v",
    "generic/098": "DataRecovery.v",
    "generic/101": "DataRecovery.v",
    "generic/486": "Xattr.v",
}


def guest_defaults(path):
    text = (ROOT / path).read_text()
    matches = re.findall(r'^\s*DEFAULT_TESTS="([^"\n]+)"$', text, re.M)
    if len(matches) != 1:
        raise ValueError(f"cannot identify the guest default rows in {path}")
    return set(matches[0].split())


def scoreboard_exclusions(path):
    """Report literal entries, not the result of an upstream test selection."""
    rows = set()
    for lineno, line in enumerate(path.read_text().splitlines(), 1):
        row = line.partition("#")[0].strip()
        if not row:
            continue
        if not re.fullmatch(rf"[a-zA-Z0-9_-]+/{ROW_NAME}", row):
            raise ValueError(f"{path}:{lineno}: expected a literal xfstests row: {row!r}")
        rows.add(row)
    return rows


def gate(text, fstype):
    """Interpret only a single literal, unindented _supported_fs declaration."""
    calls = re.findall(r"^[ \t]*_supported_fs[ \t]+([^\n]*)", text, re.M)
    plain = re.findall(r"^_supported_fs[ \t]+([a-z0-9^ \t]+)$", text, re.M)
    if len(calls) != 1 or len(plain) != 1:
        return "unresolved"
    # Match the order of common/rc::_check_supported_fs, including an
    # explicit matching type that returns before a later exclusion.
    any_fs = False
    for token in plain[0].split():
        if token == f"^{fstype}":
            return "excluded"
        if token == fstype:
            return "conditional"
        if token == "generic" or token.startswith("^"):
            any_fs = True
    return "conditional" if any_fs else "excluded"


def applies(suite, text, fstype):
    if suite == "selftest":
        return "runner-selftest"
    if suite == "perf":
        return "separate-performance-profile"
    if suite not in {"generic", "shared", fstype}:
        # Group selection and filesystem support are different checks.
        return "separate-filesystem-group"
    return gate(text, fstype)


def prerequisite_gaps(text, fstype):
    # Only direct, unindented calls in the pin. A match does not assert
    # the row reaches that call, or that it has no other limitations.
    gaps = []
    if fstype == "fuse":
        for command, gap in (("fiemap", "fiemap"), ("fcollapse", "collapse-range"),
                             ("finsert", "insert-range")):
            probe = rf"""^_require_xfs_io_command[ \t]+(?:{command}|"{command}"|'{command}')[ \t]*$"""
            if re.search(probe, text, re.M):
                gaps.append(gap)
        if re.search(r"^_init_flakey[ \t]*$", text, re.M):
            gaps.append("dm-flakey-scratch")
        if re.search(r'^_require_local_device[ \t]+(?:\$SCRATCH_DEV|"\$SCRATCH_DEV")[ \t]*$', text, re.M):
            gaps.append("local-scratch-device")
        if re.search(r'^_require_block_device[ \t]+(?:\$SCRATCH_DEV|"\$SCRATCH_DEV")[ \t]*$', text, re.M):
            gaps.append("block-scratch-device")
        if re.search(r"^_require_freeze[ \t]*$", text, re.M):
            gaps.append("filesystem-freeze")
        if re.search(r"^_require_renameat2[ \t]+whiteout[ \t]*$", text, re.M):
            gaps.append("rename-whiteout")
        if re.search(r"^_require_chattr[ \t]+ia[ \t]*$", text, re.M):
            gaps.append("inode-flags")
    if fstype in {"fuse", "tidefs"} and re.search(r"^_require_scratch_shutdown[ \t]*$", text, re.M):
        gaps.append("scratch-shutdown")
    if fstype in {"fuse", "tidefs"} and re.search(r"^_require_dm_target[ \t]+snapshot[ \t]*$", text, re.M):
        gaps.append("dm-snapshot-scratch")
    if fstype in {"fuse", "tidefs"} and re.search(r"^_scratch_mkfs_sized[ \t]", text, re.M):
        gaps.append("sized-scratch")
    if fstype in {"fuse", "tidefs"} and re.search(r"^_require_logstate[ \t]*$", text, re.M):
        # The pinned common/log helper only admits XFS, ext4 and F2FS.
        gaps.append("scratch-logstate")
    return ",".join(gaps) or "-"


def inventory(upstream):
    git = ["git", "-C", upstream]
    actual = sp.check_output([*git, "rev-parse", "HEAD"], text=True).strip()
    if actual != PIN:
        raise ValueError(f"expected upstream pin {PIN}, got {actual}")
    if sp.check_output([*git, "status", "--porcelain", "--untracked-files=all", "--ignored"],
                       text=True).strip():
        raise ValueError("requires a clean, unbuilt checkout of the pin")
    fuse = guest_defaults("nix/vm/fuse-xfstests-validation.nix")
    native = guest_defaults("nix/vm/k7-vfs-xfstests-validation.nix")
    exclusions = scoreboard_exclusions(ROOT / SCOREBOARD_EXCLUSIONS)
    seen = set()
    for directory in sorted((upstream / "tests").iterdir()):
        if not (directory / "Makefile").is_file():
            continue
        groups = sp.check_output(["../../tools/mkgroupfile", "-"], cwd=directory,
                                 text=True, timeout=30)
        for line in groups.splitlines():
            if not line or line.startswith("#"):
                continue
            name, *tags = line.split()
            row = f"{directory.name}/{name}"
            if not re.fullmatch(ROW_NAME, name) or row in seen:
                raise ValueError(f"invalid or repeated registration: {row}")
            script = directory / name
            if not script.is_file() or not list(directory.glob(f"{name}.out*")):
                raise ValueError(f"registered row without script or expected output: {row}")
            seen.add(row)
            text = script.read_text(encoding="utf-8", errors="surrogateescape")
            reqs = sorted(set(re.findall(r"^[ \t]*(_require_[a-zA-Z0-9_]+)\b", text, re.M)))
            model = MODELS.get(row, "")
            yield (row, ",".join(tags), applies(directory.name, text, "fuse"),
                   applies(directory.name, text, "tidefs"),
                   "yes" if row in fuse else "no", "yes" if row in native else "no",
                   ",".join(reqs), "observation" if model else "unmapped", model or "-",
                   prerequisite_gaps(text, "fuse"), prerequisite_gaps(text, "tidefs"),
                   "yes" if row in exclusions else "no")
    if not seen or not (fuse | native | MODELS.keys()) <= seen:
        raise ValueError("guest defaults or model mappings refer to unregistered rows")
    if missing := exclusions - seen:
        raise ValueError(f"{SCOREBOARD_EXCLUSIONS}: unregistered rows: {', '.join(sorted(missing))}")
    for models in MODELS.values():
        for model in models.split(","):
            if not (HERE / model).is_file():
                raise ValueError(f"missing mapped model: {model}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("upstream", type=Path, help="clean xfstests git checkout at the pinned revision")
    args = parser.parse_args()
    try:
        rows = list(inventory(args.upstream.resolve(strict=True)))
    except (OSError, ValueError, sp.SubprocessError) as error:
        parser.exit(1, f"xfstests inventory: {error}\n")
    out = csv.writer(sys.stdout, delimiter="\t", lineterminator="\n")
    out.writerow(("row", "groups", "fuse_gate", "native_gate", "fuse_default", "native_default",
                  "direct_require_calls", "model_scope", "models",
                  "fuse_prerequisite_gaps", "native_prerequisite_gaps",
                  "fuse_scoreboard_exclusion_listed"))
    out.writerows(rows)


if __name__ == "__main__":
    main()
