#!/bin/bash
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME=/root
export TIDEFS_ROOT_AUTHENTICATION_KEY_HEX=$(printf '37%.0s' {1..32})
usage() {
  echo 'usage: discard-refill.sh INSTALLED_TIDEFSCTL PRIVATE_SCRATCH standalone|mounted [--restart-after-discard] [--with-file-grant] [--with-retained-snapshot] [--three-rounds] [--mirror|--erasure] [--coherency=strict|--coherency=writeback]' >&2
  exit 2
}
[[ $# -ge 3 && $# -le 9 && ($3 == standalone || $3 == mounted) ]] || usage
restart=0 grant=0 retain=0 repeat=0 coherency=0 roster=0
for option in "${@:4}"; do
  case "$option" in
    --restart-after-discard) [[ $restart == 0 ]] || usage; restart=1 ;;
    --with-file-grant) [[ $grant == 0 ]] || usage; grant=1 ;;
    --with-retained-snapshot) [[ $retain == 0 ]] || usage; retain=1 ;;
    --mirror|--erasure) [[ $roster == 0 ]] || usage; roster=1 ;;
    --three-rounds) [[ $repeat == 0 ]] || usage; repeat=1 ;;
    --coherency=strict|--coherency=writeback) [[ $3 == mounted && $coherency == 0 ]] || usage; coherency=1 ;;
    *) usage ;;
  esac
done
[[ $grant == 0 || ($3 == mounted && $restart == 1) ]] || usage
[[ $retain == 0 || $grant == 1 ]] || usage
[[ $repeat == 0 || $retain == 1 ]] || usage
[[ $roster == 0 || ($3 == mounted && $repeat == 1) ]] || usage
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
