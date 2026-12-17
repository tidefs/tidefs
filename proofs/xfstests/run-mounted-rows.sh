#!/bin/sh
# SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
# Run inside an exclusively owned Linux test guest, not on a shared host.
set -eu
die() { echo "$*" >&2; exit 1; }
[ "$#" -ge 1 ] || die "usage: $0 /absolute/path/to/built-xfstests [generic/001|generic/002|generic/004|generic/005|generic/006|generic/007 ...]"
[ "$(uname -s):$(id -u)" = Linux:0 ] || die 'requires a disposable Linux guest and root'
[ -c /dev/fuse ] || die '/dev/fuse unavailable'
unshare --mount --propagation private true || die 'requires a private mount namespace per check'
[ ! -e /etc/xfsqa.config ] || die 'refusing a system-wide xfstests configuration'
suite=$(cd "$1" && pwd -P)
shift
[ "$#" -gt 0 ] || set -- generic/004 generic/002
seen=' '
for row do
    case $row in generic/001|generic/002|generic/004|generic/005|generic/006|generic/007) ;; *) die "unsupported row: $row";; esac
    case $seen in *" $row "*) die "duplicate row: $row";; esac
    seen="$seen$row "
done
decoder=$(cd "$(dirname "$0")/../../scripts" && pwd -P)/xfstests-single-pass.awk
[ -r "$decoder" ] || die 'missing single-row summary decoder'
ctl=$(command -v tidefsctl) || die 'tidefsctl not on PATH'
case "$ctl" in /*) ;; *) die 'expected an absolute tidefsctl path';; esac
for f in check ltp/fsstress; do
    [ -x "$suite/$f" ] || die "missing executable: $suite/$f"
done
[ -s "$suite/tests/generic/group.list" ] || die 'missing upstream generic group.list'

# Pin the driver and each selected script/golden, without requiring helpers
# from rows that weren't requested. The built suite must come from this tag.
(cd "$suite"
    echo '4c7a0fe3f7ca3eef4e0099d0a60e29c067d4b30886f3e2578054fcabbeaeda47  check' | sha256sum -c -
    for row do
        [ -x "tests/$row" ] || die "missing executable: tests/$row"
        case $row in
            generic/001) [ -x src/fill ] || die 'missing executable: src/fill'
                script=a0da313e02bc6f8d6dc500a0e0cfb08cb4dbda67bf3ac0e3eac191a3ca736391
                golden=6847650dd6892ee4e3402d4502577e437d46c059d37818d45907b1a1db6d2c7a;;
            generic/002) [ -x src/lstat64 ] || die 'missing executable: src/lstat64'
                script=d5884ccb63879290e37a5766b231d1d420b00c88adb4dd50b8000a7b7bacd750
                golden=ab44b019d43dc299b05eea76871b4113a756a1cd802f2bb893cd0c153a407097;;
            generic/004)
                script=39ba45304bcb462679351c5db26690d872bc4501b5d0aac4e91752ba6e90e352
                golden=331a1baca4648452614f8f8b68d4f4dff411093e0a83278b52b3da5c77e2e544;;
            generic/005)
                script=ee6a652ab3eb2dc58bf3d5fa1c97d0f6cbf69824e4343dfed6281e483250b632
                golden=1599e1c3e9970ca9487646f093267fa27c56e9297c016d81d6ab2194a481ba38;;
            generic/006) [ -x src/permname ] || die 'missing executable: src/permname'
                script=e742f8c534bef8f9550c3255dd9a0a4d928ddb076cf889b4ad46cd33b2eab921
                golden=0eab6436928498ddc8b413e00dcf21149bc3647c61f9136a82f27f979ebfe21d;;
            generic/007) [ -x src/nametest ] || die 'missing executable: src/nametest'
                script=64a454597d70924b012fd2c8b38bbe0539821344532cda0a42bd31d7a58b6812
                golden=aae65f6d8e14885da37d7ae83d4edbb73c5ab37dd3754594aa1ef7dadea0d1d9;;
        esac
        printf '%s  %s\n' "$script" "tests/$row" "$golden" "tests/$row.out" | sha256sum -c -
    done
)

case $seen in *' generic/007 '*) sh "$(dirname "$0")/check-nametest-runtime.sh" "$suite" || die 'generic/007 control failed before pool creation';; esac
base=$(mktemp -d /tmp/tidefs-rows.XXXXXX)
echo "Run directory (retained): $base"
mnt=$base/mnt
tag=qa-${base##*.}
device=$base/device.tidefs
owner=
mounted() {
    awk -v src="$tag" -v dst="$mnt" '$1 == src && $2 == dst && $3 == "fuse" { n++ } END { exit n != 1 }' /proc/mounts
}
cleanup() {
    rc=$?
    trap - EXIT INT TERM
    if mounted; then umount "$mnt" || rc=1; fi
    if [ -n "$owner" ]; then
        kill -TERM "$owner" 2>/dev/null || :
        wait "$owner" || rc=1
    fi
    exit "$rc"
}
trap cleanup EXIT
trap 'exit 1' INT TERM
mkdir -p "$mnt" "$base/configs" "$base/suite/tests/generic"
# Keep check's working files private. Do not copy previous results, a .git
# directory, local.config, or anything referenced by links in those trees.
cp "$suite/check" "$base/suite/check"
for path in common src ltp; do ln -s "$suite/$path" "$base/suite/$path"; done
cp "$suite/tests/generic/group.list" "$base/suite/tests/generic/"
for row do
    cp "$suite/tests/$row" "$suite/tests/$row.out" "$base/suite/tests/generic/"
done
cd "$base/suite"
cat > local.config <<EOF
FSTYP=fuse
TEST_DEV=$tag
TEST_DIR=$mnt
EOF
TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(od -An -N32 -tx1 /dev/urandom | tr -d ' \n')
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX
[ "${#TIDEFS_ROOT_AUTHENTICATION_KEY_HEX}" = 64 ] || die 'could not generate pool key'
truncate -s 2147483648 "$device"
"$ctl" pool create "$tag" --no-mount --file-devices --devices "$device"
"$ctl" pool import "$tag" --foreground --exit-on-unmount --mountpoint "$mnt" --devices "$device" --fs-name "$tag" \
    --coherency writeback --writeback-cache --content-capacity-bytes 2147483648 \
    --options relatime,dev,allow_other >"$base/mount.log" 2>&1 &
owner=$!
for _ in $(seq 1 100); do
    mounted && break
    kill -0 "$owner" 2>/dev/null || break
    sleep 0.1
done
mounted || { cat "$base/mount.log" >&2; die 'TideFS mount not ready'; }
for row do
    result=$base/result-${row#*/}
    mkdir "$result"
    mounted && kill -0 "$owner" || die "lost TideFS mount before $row"
    # check unmounts TEST_DEV at section exit. Let it detach its copy, not
    # the fixture the runner owns and verifies between rows.
    if ! env -i PATH="$PATH" HOME="$base" LC_ALL=C HOST_CONFIG_DIR="$base/configs" \
        RESULT_BASE="$result" unshare --mount --propagation private ./check "$row" >"$result/stdout" 2>&1; then
        cat "$result/stdout" >&2; die "upstream check failed for $row"
    fi
    cat "$result/check.log"
    awk -v row="$row" -f "$decoder" "$result/check.log" || die "no exact pass for $row"
    [ ! -e "$result/$row.notrun" ] && [ ! -e "$result/$row.out.bad" ] || die "unexpected result artifact for $row"
    mounted && kill -0 "$owner" || die "lost TideFS mount during $row"
done
