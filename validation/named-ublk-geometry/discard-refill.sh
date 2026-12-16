#!/bin/bash
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME=/root
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(printf '37%.0s' {1..32})
if [[ $# -lt 3 || $# -gt 4 || ($3 != standalone && $3 != mounted) || (${4:-} != '' && $4 != --restart-after-discard) ]]; then
  echo 'usage: discard-refill.sh INSTALLED_TIDEFSCTL PRIVATE_SCRATCH standalone|mounted [--restart-after-discard]' >&2
  exit 2
fi
cli=$(realpath -e -- "$1"); test -f "$cli" && test -x "$cli"
[[ $(id -u) == 0 && $(readlink /proc/self/ns/mnt) != "$(readlink /proc/1/ns/mnt)" ]]
test -c /dev/ublk-control; test -c /dev/fuse; test -d /run/tidefs
mount -t tmpfs -o size=8m,mode=700 tmpfs /run/tidefs
umask 077
case_dir=$(mktemp -d "$(realpath -e -- "$2")/discard-refill.$3.XXXXXXXX")
echo "case: $case_dir"
exec > "$case_dir/result.log" 2>&1
trap 'rc=$?; printf "CASE-EXIT=%s\n" "$rc"; exit "$rc"' EXIT
sha256sum "$cli"
python3 -I -u "$(dirname "$(realpath "$0")")/discard-refill.py" "$case_dir" "$cli" "${@:3}"
