#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
umask 077
profile=$1; cli=$2; export QA077_RUN=$3 QA077_BUNDLE=$4;
[[ $QA077_RUN = /*/pinned-077.???????? && -d $QA077_RUN && -d $QA077_BUNDLE ]]
mount -t tmpfs -o size=8m,mode=0700 tidefs-qa /run/tidefs
mkdir "$QA077_RUN/inputs"
image="$QA077_RUN/inputs.img"
(set -o noclobber; : > "$image")
cleanup() {
    if findmnt -rn -M "$QA077_RUN/inputs" >/dev/null; then
        umount "$QA077_RUN/inputs" || { echo 'source image still owned; preserving' >&2; return 1; }
    fi

}
trap cleanup EXIT
truncate -s 720M "$image"
mkfs.ext4 -F -q -O '^dir_index' "$image"
mount -t ext4 -o loop,noatime,nosuid,nodev,noexec "$image" "$QA077_RUN/inputs"
export MIXED_SOURCE="$QA077_RUN/inputs/original" REPLACEMENT_SOURCE="$QA077_RUN/inputs/xor"
export COLD_SNAPSHOT="$QA077_BUNDLE/snapshot-tree.py" SUPERVISED_CARRIER="$QA077_BUNDLE/carrier"
# Generate bytes outside the mounted source carrier; remove this owned directory before the measured run.
python3 -I "$QA077_BUNDLE/fixture.py" create "$QA077_BUNDLE/fixture.tsv" "$QA077_RUN/seed" "$MIXED_SOURCE" "$REPLACEMENT_SOURCE"
find "$QA077_RUN/seed" -depth -delete
"$QA077_BUNDLE/pinned-owner-loss" "$profile" "$cli" > "$QA077_RUN/row.log" 2>&1 || { cat "$QA077_RUN/row.log"; exit 1; }
cat "$QA077_RUN/row.log"
casepath=$(sed -n 's/^case: //p' "$QA077_RUN/row.log")/work
[[ $casepath = "$QA077_RUN/$profile."????????/work && -d $casepath ]]
grep -Fx 'default:user:fsgqa:rwx' "$casepath/copy-2.trace.default-acl"
python3 -I "$QA077_BUNDLE/fixture.py" verify "$QA077_BUNDLE/fixture.tsv" "$casepath" "$MIXED_SOURCE" "$REPLACEMENT_SOURCE"
