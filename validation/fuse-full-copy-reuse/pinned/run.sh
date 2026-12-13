#!/bin/bash
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
set -euo pipefail
umask 077
export HOME=/root PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C
: "${1:?profile strict|writeback}" "${2:?CLI path}" "${3:?private Linux scratch}" \
  "${4:?pinned xfstests Git checkout}" "${5:?fsstress built from the pinned checkout}"
[[ $# = 5 && $EUID = 0 && ( $1 = strict || $1 = writeback ) ]]
profile=$1; cli=$(realpath -e -- "$2"); scratch=$(realpath -e -- "$3")
[[ -f $cli && -x $cli && -d $scratch && $scratch != / && $(stat -c '%u:%a' -- "$scratch") = 0:700 ]]
[[ $scratch =~ ^/[a-zA-Z0-9._/-]+$ && $cli =~ ^/[a-zA-Z0-9._/-]+$ ]]
bundle=$(dirname -- "$(realpath -e -- "${BASH_SOURCE[0]}")")
xfstests=$(realpath -e -- "$4"); fsstress=$(realpath -e -- "$5")
pin=33144e0693b5d70c81e5cf142d02e5e6dd7bd5ce
[[ $(git -C "$xfstests" rev-parse HEAD) = "$pin" && -f $fsstress && -x $fsstress ]]
[[ -d /run/tidefs && ! -L /run/tidefs && -c /dev/fuse ]]
for cmd in mkfs.ext4 losetup udevadm strace setfacl getfacl findmnt fusermount3 timeout python3; do
    command -v "$cmd" >/dev/null
done
export QA077_XFSTESTS=$xfstests QA077_XFSTESTS_PIN=$pin QA077_FSSTRESS=$fsstress
run=$(mktemp -d "$scratch/pinned-077.XXXXXXXX")
echo "run: $run"
sha256sum "$cli" "$fsstress" > "$run/inputs.sha256"
status=0
unshare --mount --propagation private "$bundle/inner.sh" "$profile" "$cli" "$run" "$bundle" || status=$?
# Loop auto-detach can complete only after the mount namespace is gone.
image="$run/inputs.img"
for ((i=0; i<20; i++)); do
    if [[ -z $(losetup -j "$image") ]]; then
        rm -f -- "$image"
        exit "$status"
    fi
    sleep .1
done
echo 'source loop cleanup incomplete; preserving source image' >&2
exit 1
