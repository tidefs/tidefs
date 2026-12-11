#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Verify before treating archive or metadata as trusted. Import only the copy
# in the new receiver-owned directory, never reread the incoming bundle.
set -euo pipefail
if [ "$#" != 4 ]; then
    echo "usage: $0 INCOMING NEW_PRIVATE_STAGE TRUSTED_SIGNERS EXPECTED_REVISION" >&2
    exit 2
fi
manifest=$(dirname -- "$(readlink -f -- "$0")")/manifest.sh
incoming=$1 stage=$2 signers=$3 revision=$4
umask 077
mkdir -- "$stage"
cp -- "$incoming/manifest" "$incoming/manifest.sig" "$stage/"
ssh-keygen -Y verify -f "$signers" -I tidefs-release -n tidefs-offline-v1 \
    -s "$stage/manifest.sig" < "$stage/manifest"
# Reject a valid signature for an older or otherwise unselected revision
# before copying an archive. The full byte comparison below checks every row.
if [ "$(sed -n '2p' "$stage/manifest")" != "revision $revision" ]; then
    echo 'signed manifest does not match the selected revision' >&2
    exit 1
fi
for file in output-paths.txt closure.json transfer.nix-export.zst; do
    cp -- "$incoming/$file" "$stage/$file"
done
bash "$manifest" "$stage" "$revision" > "$stage/computed"
if ! cmp -s -- "$stage/manifest" "$stage/computed"; then
    echo 'signed manifest does not match the received bytes' >&2
    exit 1
fi
