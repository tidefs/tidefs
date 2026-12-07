# The extent command is a fixed selection of mounted K7 probes, not a second
# VM or verdict implementation. No crash or remount is part of this matrix.
{ pkgs, k7VfsXfstestsValidation }:
pkgs.writeShellScriptBin "tidefs-kmod-extent-validation" ''
  set -euo pipefail
  usage() {
    echo 'Usage: tidefs-kmod-extent-validation [--timeout SECONDS] [--keep-tmp] [--output JSON]'
    echo 'Check truncate/regrow, hole punching, zeroing and reservation on the selected K7 pool.'
    echo 'Success requires every probe to pass. Without --output the K7 run directory is retained.'
  }
  args=(--timeout "''${TIDEFS_KMOD_EXTENT_TIMEOUT:-300}")
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --timeout|--output) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; args+=("$1" "$2"); shift 2 ;;
      --keep-tmp) args+=("$1"); shift ;;
      --help|-h) usage; exit 0 ;;
      *) usage >&2; exit 2 ;;
    esac
  done
  if [ -n "''${TIDEFS_KMOD_EXTENT_TMPDIR:-}" ]; then
    export TIDEFS_K7_TFS_XFSTESTS_TMPDIR="$TIDEFS_KMOD_EXTENT_TMPDIR"
  fi
  exec ${k7VfsXfstestsValidation}/bin/tidefs-k7-vfs-xfstests-validation \
    --tests 'tidefs/truncate-regrow tidefs/punch-zero tidefs/reserve-holes' \
    --require-all-pass "''${args[@]}"
''
