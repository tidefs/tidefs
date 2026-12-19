# TideFS: FUSE userspace xfstests validation in QEMU.
#
# Mounts a TideFS FUSE filesystem inside a pinned stable Linux QEMU VM,
# executes the xfstests generic test group, and produces tier-classified
# validation rows with pass/fail/unsupported/skip/blocked classification.
#
# Validation tier:
#   MountedUserspace  xfstests results from live FUSE mount (QEMU)
#
# Dependencies:
#   - the pinned stable Linux kernel with FUSE support (fuse.ko)
#   - tidefsctl canonical pool lifecycle binary
#   - xfstests package from nixpkgs
#   - QEMU with KVM acceleration
#   - busybox for initrd userspace
#
# Environment refusal: in environments without /dev/kvm or fuse.ko,
# produces REFUSAL-classified validation rows.
{
  pkgs,
  linuxKernelStable,
  tidefsPackage,
  xfstests,
}:

let
  fuseXfstestsValidationScript = pkgs.writeShellScriptBin "tidefs-fuse-xfstests-validation" ''
    set -euo pipefail

    QEMU_BIN="${pkgs.qemu}/bin/qemu-system-x86_64"
    BUSYBOX="${pkgs.busybox}/bin/busybox"
    GLIBC_LIB="${pkgs.glibc}/lib"
    LDD_BIN="${pkgs.lib.getBin pkgs.glibc}/bin/ldd"
    XZ_BIN="${pkgs.xz}/bin/xz"
    DEFAULT_KERNEL_IMG="${linuxKernelStable}/bzImage"
    DEFAULT_KERNEL_VMLINUX="${linuxKernelStable.dev}/vmlinux"
    DEFAULT_MODULE_DIR="${linuxKernelStable}/lib/modules/${linuxKernelStable.version}"
    KERNEL_IMG="''${TIDEFS_FUSE_XFSTESTS_KERNEL_IMG:-$DEFAULT_KERNEL_IMG}"
    KERNEL_VMLINUX="''${TIDEFS_FUSE_XFSTESTS_KERNEL_VMLINUX:-$DEFAULT_KERNEL_VMLINUX}"
    CPIO="${pkgs.cpio}/bin/cpio"
    SOCAT_BIN="${pkgs.socat}/bin/socat"
    MODULE_DIR="''${TIDEFS_FUSE_XFSTESTS_MODULE_DIR:-$DEFAULT_MODULE_DIR}"
    TIDEFSCTL="${tidefsPackage}/bin/tidefsctl"
    XFSTESTS_BIN="${xfstests}/bin/xfstests-check"
    BASH_BIN="${pkgs.bash}/bin/bash"
    PERL_BIN="${pkgs.perl}/bin/perl"
    BC_BIN="${pkgs.bc}/bin/bc"
    XFSIO_BIN="${pkgs.xfsprogs}/bin/xfs_io"
    READLINK_BIN="${pkgs.coreutils}/bin/readlink"
    DF_BIN="${pkgs.coreutils}/bin/df"
    MV_BIN="${pkgs.coreutils}/bin/mv"
    RM_BIN="${pkgs.coreutils}/bin/rm"
    TRUNCATE_BIN="${pkgs.coreutils}/bin/truncate"
    MD5SUM_BIN="${pkgs.coreutils}/bin/md5sum"
    CHMOD_BIN="${pkgs.coreutils}/bin/chmod"
    GAWK_BIN="${pkgs.gawk}/bin/gawk"
    TIMEOUT_BIN="${pkgs.coreutils}/bin/timeout"
    OD_BIN="${pkgs.lib.getBin pkgs.coreutils}/bin/od"
    TAC_BIN="${pkgs.lib.getBin pkgs.coreutils}/bin/tac"
    TAR_BIN="${pkgs.lib.getBin pkgs.gnutar}/bin/tar"
    MKFS_EXT4_BIN="${pkgs.e2fsprogs}/bin/mkfs.ext4"
    ATTR_BIN="${pkgs.lib.getBin pkgs.attr}/bin/attr"
    GETFATTR_BIN="${pkgs.lib.getBin pkgs.attr}/bin/getfattr"
    SETFATTR_BIN="${pkgs.lib.getBin pkgs.attr}/bin/setfattr"
    CHACL_BIN="${pkgs.lib.getBin pkgs.acl}/bin/chacl"
    GETFACL_BIN="${pkgs.lib.getBin pkgs.acl}/bin/getfacl"
    SETFACL_BIN="${pkgs.lib.getBin pkgs.acl}/bin/setfacl"
    FIO_BIN="${pkgs.lib.getBin pkgs.fio}/bin/fio"
    MOUNT_BIN="${pkgs.util-linux}/bin/mount"
    FINDMNT_BIN="${pkgs.util-linux}/bin/findmnt"
    GMP_LIB="${pkgs.gmp}/lib"
    XFSTESTS_LIB="${xfstests}/lib/xfstests"

    TMPDIR="''${TIDEFS_FUSE_XFSTESTS_TMPDIR:-/tmp/tidefs-fuse-xfstests-validation}"
    TIMEOUT_SEC="''${TIDEFS_FUSE_XFSTESTS_TIMEOUT:-1200}"
    PER_TEST_TIMEOUT_SEC="''${TIDEFS_FUSE_XFSTESTS_PER_TEST_TIMEOUT:-180}"
    GENERIC_013_TIMEOUT_SEC="''${TIDEFS_FUSE_XFSTESTS_GENERIC_013_TIMEOUT:-900}"
    QEMU_MEMORY_MB="''${TIDEFS_FUSE_XFSTESTS_QEMU_MEMORY_MB:-2048}"
    STORE_IMAGE_MB="''${TIDEFS_FUSE_XFSTESTS_STORE_IMAGE_MB:-8192}"
    CRASHDUMP_MODE="''${TIDEFS_FUSE_XFSTESTS_CRASHDUMP:-0}"
    PANIC_ON_WARN_MODE="''${TIDEFS_FUSE_XFSTESTS_PANIC_ON_WARN:-0}"
    CRASH_BIN="''${TIDEFS_FUSE_XFSTESTS_CRASH_BIN:-/usr/bin/crash}"
    DEFAULT_TESTS="generic/001 generic/002 generic/003 generic/004 generic/005 generic/006 generic/007 generic/008 generic/009 generic/010 generic/011 generic/012 generic/013"

    usage() {
      cat <<EOF
Usage: tidefs-fuse-xfstests-validation [--timeout SECONDS] [--keep-tmp]
       [--tests "generic/001 generic/002 ..."] [--output JSON]
       [--trace-xfstests]

Run xfstests generic tests against a FUSE-mounted TideFS filesystem inside
a QEMU VM. Produces tier-classified validation rows in JSON format.

Options:
  --timeout SECONDS    QEMU boot timeout (default: $TIMEOUT_SEC)
  --keep-tmp           Do not remove temp directory on exit
  --tests "T1 T2 ..."  Space-separated test names to run
                       (default: generic/001-generic/013 smoke tranche)
  --output FILE        Write JSON validation to FILE, alongside its log and manifest
                       Choose a file path other than a report sidecar name
  --trace-xfstests     Enable bash xtrace for the guest xfstests check script
  --help, -h           Show this message

Environment:
  TIDEFS_FUSE_XFSTESTS_QEMU_MEMORY_MB  Guest RAM in MiB (default: $QEMU_MEMORY_MB)
  TIDEFS_FUSE_XFSTESTS_STORE_IMAGE_MB  Guest /store disk image in MiB (default: $STORE_IMAGE_MB)
  TIDEFS_FUSE_XFSTESTS_PANIC_ON_WARN   Set guest panic-on-warning/lockup knobs (0/1)
  TIDEFS_FUSE_XFSTESTS_CRASHDUMP       Dump guest memory through QMP on panic/timeout (0/1)
  TIDEFS_FUSE_XFSTESTS_GENERIC_013_TIMEOUT
                                      Focused generic/013 stress timeout in seconds
                                      (default: $GENERIC_013_TIMEOUT_SEC)
  TIDEFS_FUSE_XFSTESTS_CRASH_BIN       crash(8) binary for vmcore analysis (default: $CRASH_BIN)
  TIDEFS_FUSE_XFSTESTS_KERNEL_IMG      Override guest kernel bzImage
  TIDEFS_FUSE_XFSTESTS_KERNEL_VMLINUX  Override vmlinux for crash(8)
  TIDEFS_FUSE_XFSTESTS_MODULE_DIR      Override guest module directory

Exit codes:
  0   All attempted tests passed or were classified non-fail
  1   One or more tests failed with product bugs
  2   Argument or environment error, or validation blocked
EOF
    }

    KEEP_TMP=0
    TEST_LIST="$DEFAULT_TESTS"
    FOCUSED_TESTS=0
    JSON_OUT=""
    TRACE_XFSTESTS=0
    TIMEOUT_EXPLICIT=0

    while [ "$#" -gt 0 ]; do
      case "$1" in
        --timeout)
          if [ "$#" -lt 2 ]; then
            echo "ERROR: --timeout requires a number of seconds" >&2
            exit 2
          fi
          TIMEOUT_SEC="$2"; TIMEOUT_EXPLICIT=1; shift 2 ;;
        --keep-tmp) KEEP_TMP=1; shift ;;
        --tests)
          if [ "$#" -lt 2 ]; then
            echo "ERROR: --tests requires a row list" >&2
            exit 2
          fi
          TEST_LIST="$2"; FOCUSED_TESTS=1; shift 2 ;;
        --output)
          if [ "$#" -lt 2 ] || [ -z "$2" ]; then
            echo "ERROR: --output requires a JSON file path" >&2
            exit 2
          fi
          JSON_OUT="$2"; shift 2 ;;
        --trace-xfstests) TRACE_XFSTESTS=1; shift ;;
        --help|-h) usage; exit 0 ;;
        *) echo "ERROR: unknown option: $1" >&2; usage >&2; exit 2 ;;
      esac
    done

    if [[ "$JSON_OUT" == */ || -d "$JSON_OUT" ]]; then
      printf 'ERROR: --output requires a JSON file path, not a directory: %q\n' "$JSON_OUT" >&2
      exit 2
    fi

    # Keep the primary report distinct from its sidecars, including on
    # case-insensitive hosts and when crash diagnostics are enabled on rerun.
    if (
      export LC_ALL=C
      shopt -s nocasematch
      case "''${JSON_OUT##*/}" in
        qemu-boot.log|summary.md|validation-manifest.json|qemu-guest-memory.elf|crash-analysis.txt|crash.cmds|qmp-dump-*.log)
          exit 0 ;;
        *) exit 1 ;;
      esac
    ); then
      printf 'ERROR: --output filename is reserved for a validation sidecar: %q\n' "$JSON_OUT" >&2
      exit 2
    fi

    # Flatten the same literal row list for guest staging and the report.
    IFS=$' \t\n' read -r -d "" -a requested_tests <<< "$TEST_LIST" || true
    if [ -z "''${requested_tests[0]-}" ]; then
      echo "ERROR: --tests requires at least one xfstests row" >&2
      exit 2
    fi
    TEST_LIST=""
    for row in "''${requested_tests[@]}"; do
      if [[ ! "$row" =~ ^[a-zA-Z0-9_-]+/[0-9]{3}[a-zA-Z0-9-]*$ ]]; then
        printf 'ERROR: invalid xfstests row: %q\n' "$row" >&2
        exit 2
      fi
      case " $TEST_LIST " in
        *" $row "*) echo "ERROR: duplicate xfstests row: $row" >&2; exit 2 ;;
      esac
      TEST_LIST="''${TEST_LIST:+$TEST_LIST }$row"
    done

    FIRST_TEST="''${TEST_LIST%% *}"
    LAST_TEST="''${TEST_LIST##* }"
    if [ "$FIRST_TEST" = "$LAST_TEST" ]; then
      TEST_SCOPE="$FIRST_TEST"
    else
      TEST_SCOPE="$FIRST_TEST-$LAST_TEST"
    fi

    # Normalize positive decimal settings before Bash arithmetic (which
    # treats leading zeros as octal) or writing JSON numbers.
    positive_decimal() {
      local value="$1" setting="$2"
      case "$value" in
        ""|*[!0123456789]*)
          printf 'invalid %s: %s\n' "$setting" "$value" >&2
          return 2 ;;
      esac
      value="''${value#"''${value%%[!0]*}"}"
      if ! [ "''${value:-0}" -gt 0 ] 2>/dev/null; then
        printf '%s must be a positive decimal integer in shell integer range\n' "$setting" >&2
        return 2
      fi
      printf '%s\n' "$value"
    }

    TIMEOUT_SEC=$(positive_decimal "$TIMEOUT_SEC" '--timeout/TIDEFS_FUSE_XFSTESTS_TIMEOUT')
    PER_TEST_TIMEOUT_SEC=$(positive_decimal "$PER_TEST_TIMEOUT_SEC" TIDEFS_FUSE_XFSTESTS_PER_TEST_TIMEOUT)
    GENERIC_013_TIMEOUT_SEC=$(positive_decimal "$GENERIC_013_TIMEOUT_SEC" TIDEFS_FUSE_XFSTESTS_GENERIC_013_TIMEOUT)
    QEMU_MEMORY_MB=$(positive_decimal "$QEMU_MEMORY_MB" TIDEFS_FUSE_XFSTESTS_QEMU_MEMORY_MB)
    STORE_IMAGE_MB=$(positive_decimal "$STORE_IMAGE_MB" TIDEFS_FUSE_XFSTESTS_STORE_IMAGE_MB)

    xfstests_timeout_for_host() {
      case "$1" in
        generic/013)
          echo "$GENERIC_013_TIMEOUT_SEC"
          ;;
        *)
          echo "$PER_TEST_TIMEOUT_SEC"
          ;;
      esac
    }

    if [ "$TIMEOUT_EXPLICIT" -eq 0 ]; then
      min_timeout_sec=600
      for requested_test in $TEST_LIST; do
        row_timeout_sec=$(xfstests_timeout_for_host "$requested_test")
        # Bash uses signed 64-bit arithmetic on the supported hosts.
        if [ "$row_timeout_sec" -gt "$((9223372036854775807 - min_timeout_sec - 30))" ]; then
          printf 'ERROR: automatic QEMU timeout exceeds shell integer range at %s; reduce row timeouts or set --timeout explicitly\n' "$requested_test" >&2
          exit 2
        fi
        min_timeout_sec=$((min_timeout_sec + row_timeout_sec + 30))
      done
      if [ "$TIMEOUT_SEC" -lt "$min_timeout_sec" ]; then
        echo "  Auto-expanding QEMU timeout from $TIMEOUT_SEC to ''${min_timeout_sec}s for requested row budgets"
        TIMEOUT_SEC="$min_timeout_sec"
      fi
    fi

    # ── Environment preflight ──────────────────────────────────────────

    HAS_KVM=0; if [ -e /dev/kvm ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then HAS_KVM=1; echo "  Acceleration: KVM (/dev/kvm available)"; else echo "  Acceleration: TCG (KVM not available)"; echo "  NOTE: TCG is slower but produces valid correctness validation."; fi

# Check KVM fallback (previously hard gate)
if false; then
      echo "ENVIRONMENT REFUSAL: /dev/kvm not available"
      echo "FUSE xfstests QEMU validation requires KVM acceleration"
      echo "This environment cannot run QEMU-based validation."
      echo "Use a host with /dev/kvm and the required Nix packages."
      exit 2
    fi

    for dep in "$QEMU_BIN" "$BUSYBOX" "$KERNEL_IMG" "$CPIO" "$LDD_BIN" "$TIDEFSCTL"; do
      if [ ! -f "$dep" ] && [ ! -x "$dep" ]; then
        echo "ERROR: dependency not found: $dep" >&2
        exit 2
      fi
    done
    if [ ! -f "$XFSTESTS_BIN" ] || [ ! -x "$XFSTESTS_BIN" ] || [ ! -d "$XFSTESTS_LIB" ]; then
      echo "ERROR: incomplete xfstests package: need $XFSTESTS_BIN and $XFSTESTS_LIB" >&2
      exit 2
    fi

    echo "=== TideFS FUSE xfstests Validation ==="
    echo "  Kernel:    $KERNEL_IMG"
    echo "  QEMU:      $QEMU_BIN"
    echo "  tidefsctl: $TIDEFSCTL"
    echo "  xfstests:  $XFSTESTS_BIN"
    echo "  Tests:     $TEST_LIST"
    echo "  Timeout:   ''${TIMEOUT_SEC}s"
    echo "  Row timeout: ''${PER_TEST_TIMEOUT_SEC}s (generic/013: ''${GENERIC_013_TIMEOUT_SEC}s)"
    echo "  Memory:    $QEMU_MEMORY_MB MiB"
    echo "  Store img: $STORE_IMAGE_MB MiB"
    echo "  Panic warn:$PANIC_ON_WARN_MODE"
    echo "  Crashdump: $CRASHDUMP_MODE"
    echo "  vmlinux:   $KERNEL_VMLINUX"
    echo ""

    # ── Resolve fuse.ko ────────────────────────────────────────────────

    FUSE_KO=""
    for candidate in \
      "$MODULE_DIR/kernel/fs/fuse/fuse.ko" \
      "$MODULE_DIR/kernel/fs/fuse/fuse.ko.xz" \
      "$MODULE_DIR/extra/fuse.ko" \
      "$MODULE_DIR/fuse.ko"; do
      if [ -f "$candidate" ]; then
        FUSE_KO="$candidate"
        break
      fi
    done

    if [ -z "$FUSE_KO" ]; then
      echo "  FUSE: no fuse.ko in module tree; guest will verify built-in support"
      FUSE_KO_AVAILABLE=0
    else
      echo "  fuse.ko: $FUSE_KO"
      FUSE_KO_AVAILABLE=1
    fi

    ldd_runtime_paths() {
      src="$1"
      [ -f "$src" ] || return 0
      if [ -x "$LDD_BIN" ]; then
        "$LDD_BIN" "$src" 2>/dev/null
      elif command -v ldd >/dev/null 2>&1; then
        ldd "$src" 2>/dev/null
      else
        true
      fi | grep -o "/nix/store/[^ ]*" | sort -u || true
    }

    # ── Collect tidefsctl shared library dependencies ──────────────────

    echo "  Collecting tidefsctl library dependencies..."
    TIDEFSCTL_LIBS=""
    TIDEFSCTL_LIBS=$(ldd_runtime_paths "$TIDEFSCTL")

    # ── Collect xfstests dependencies ─────────────────────────────────

    XFSTESTS_LIBS=""
    XFSTESTS_LIBS=$(ldd_runtime_paths "$XFSTESTS_BIN")

    # ── Set up temp directory ──────────────────────────────────────────

    RUN_DIR="$TMPDIR/validation-$$"
    mkdir -p "$RUN_DIR"/{bin,dev,proc,sys,tmp,etc,lib/modules,mnt/tidefs,store,usr/lib,var/lib/tidefs}

    ensure_run_dir() {
      dst="$1"
      case "$dst" in
        "$RUN_DIR"|"$RUN_DIR"/*) ;;
        *)
          echo "ERROR: refusing to prepare path outside run directory: $dst" >&2
          exit 2
          ;;
      esac

      current="$RUN_DIR"
      rel="''${dst#$RUN_DIR}"
      rel="''${rel#/}"
      chmod u+w "$current" 2>/dev/null || true

      old_ifs="$IFS"
      IFS='/'
      for part in $rel; do
        [ -n "$part" ] || continue
        chmod u+w "$current" 2>/dev/null || true
        if [ -L "$current/$part" ]; then
          rm -f "$current/$part"
        fi
        if [ ! -d "$current/$part" ]; then
          mkdir "$current/$part"
        fi
        current="$current/$part"
        chmod u+w "$current" 2>/dev/null || true
      done
      IFS="$old_ifs"
    }

    copy_nix_store_file() {
      src="$1"
      executable="''${2:-0}"
      [ -f "$src" ] || return 0

      dst_dir="$RUN_DIR/$(dirname "$src")"
      ensure_run_dir "$dst_dir"
      cp -f "$src" "$dst_dir/"
      if [ "$executable" = "1" ]; then
        chmod +x "$dst_dir/$(basename "$src")" 2>/dev/null || true
      fi
    }

    copy_ldd_runtime_deps() {
      src="$1"
      ldd_runtime_paths "$src" | while read -r lib; do
        [ -f "$lib" ] || continue
        copy_nix_store_file "$lib" 0 2>/dev/null || true
        cp -f "$lib" "$RUN_DIR/usr/lib/" 2>/dev/null || true
      done
    }

    copy_runtime_binary() {
      src="$1"
      link_name="''${2:-}"
      [ -f "$src" ] || return 0

      copy_nix_store_file "$src" 1 2>/dev/null || true

      if [ -n "$link_name" ]; then
        rm -f "$RUN_DIR/bin/$link_name"
        ln -sf "$src" "$RUN_DIR/bin/$link_name" 2>/dev/null || true
      fi

      copy_ldd_runtime_deps "$src"
    }

    cleanup() {
      if [ "$KEEP_TMP" -eq 1 ]; then
        echo "  Keeping temp directory: $RUN_DIR"
      else
        rm -rf "$RUN_DIR"
      fi
    }
    trap cleanup EXIT

    # ── Generate root authentication key ──────────────────────────────

    ROOT_AUTH_KEY=""
    if [ -r /dev/urandom ]; then
      ROOT_AUTH_KEY=$(od -A n -t x1 -N 32 /dev/urandom 2>/dev/null | tr -d ' \n' || true)
    fi
    if [ -z "$ROOT_AUTH_KEY" ]; then
      # Fixed test-only key when /dev/urandom is unavailable.
      ROOT_AUTH_KEY="000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
    fi
    echo "  Root auth key: $ROOT_AUTH_KEY"

    # ── Populate initrd ────────────────────────────────────────────────

    cp ${../../scripts/xfstests-single-pass.awk} "$RUN_DIR/etc/xfstests-single-pass.awk"
    cp "$BUSYBOX" "$RUN_DIR/bin/busybox"
    chmod +x "$RUN_DIR/bin/busybox"
    for applet in sh ls cat echo mount grep insmod rmmod dmesg sleep poweroff \
                  reboot mknod mkdir rmdir dd stat cp mv rm touch find wc sync \
                  expr head tail cut kill ps test seq du dirname basename \
                  readlink tr cmp diff setsid od uname date mountpoint umount timeout sed mktemp chmod chown awk sort uniq xargs which tr ln tee hostname df pgrep id logger truncate; do
      ln -sf busybox "$RUN_DIR/bin/$applet"
    done
    cat > "$RUN_DIR/etc/passwd" << 'PASSWD'
root:x:0:0:root:/root:/bin/sh
nobody:x:65534:65534:nobody:/tmp:/bin/sh
PASSWD
    cat > "$RUN_DIR/etc/group" << 'GROUP'
root:x:0:
nobody:x:65534:
GROUP

    # Copy the canonical lifecycle binary and its runtime libraries.
    copy_runtime_binary "$TIDEFSCTL" tidefsctl

    # ── Install functional mount helper ──────────────────────────────
    cat > "$RUN_DIR/bin/tidefs-preview" << 'MOUNTHELPER'
#!/bin/sh
# TideFS FUSE mount helper for xfstests.
# Called as: tidefs-preview <device> <mountpoint> [-o opts]
# or:        tidefs-preview <mountpoint> [-o opts]
set -e
dev="tidefs-xfstests-root"
mnt=""
mount_opts="relatime,dev,allow_other"
mount_read_only=""
mount_coherency="writeback"
mount_content_capacity_bytes="2147483648"
mount_slow_request_diagnostics="''${TIDEFS_FUSE_SLOW_REQUEST_DIAGNOSTICS:-1}"
mount_slow_request_ms="''${TIDEFS_FUSE_SLOW_REQUEST_MS:-1000}"
mount_slow_request_report_ms="''${TIDEFS_FUSE_SLOW_REQUEST_REPORT_MS:-5000}"
merge_mount_opts() {
    # MountOptions::parse takes the last option in each family. Pass supported
    # options in order, without expanding unknown tokens as filename patterns.
    remaining="$1,"
    while [ -n "$remaining" ]; do
        opt="''${remaining%%,*}"
        remaining="''${remaining#*,}"
        case "$opt" in
            atime|strictatime|relatime|noatime|nodiratime|diratime|sync|async|allow_other|noallow_other|dev|nodev)
                mount_opts="$mount_opts,$opt"
                ;;
            ro)
                mount_read_only="--read-only"
                ;;
            rw)
                mount_read_only=""
                ;;
        esac
    done
}
if [ "$#" -ge 2 ] && [ "''${2#/}" != "$2" ]; then
    dev="$1"
    mnt="$2"
    shift 2
else
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -o)
                shift
                [ "$#" -gt 0 ] && merge_mount_opts "$1"
                ;;
            -o*)
                merge_mount_opts "''${1#-o}"
                ;;
            /*)
                mnt="$1"
                break
                ;;
        esac
        shift
    done
fi
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o)
            shift
            [ "$#" -gt 0 ] && merge_mount_opts "$1"
            ;;
        -o*)
            merge_mount_opts "''${1#-o}"
            ;;
    esac
    shift
done
[ -z "$mnt" ] && exit 1
mkdir -p "$mnt" || exit 1
# The generated guest mountpoints and source labels contain no whitespace.
# A cycle mount requests a fresh owner, even when the previous source matches.
check_mount_state() {
    awk -v target="$mnt" -v source="$dev" -v want="$1" '
        function mode(opts,    ro,rw) {
            ro = opts ~ /(^|,)ro(,|$)/; rw = opts ~ /(^|,)rw(,|$)/
            return ro == rw ? "" : (ro ? "ro" : "rw")
        }
        NF < 10 || $(NF-3) != "-" { bad = 1; next }
        $5 == target {
            seen++
            if ($4 != "/" || $(NF-2) != "fuse" || $(NF-1) != source) next
            view = mode($6); sb = mode($NF)
            if (view == "" || sb == "") next
            if ((view == "ro" || sb == "ro" ? "ro" : "rw") == want) matched++
        }
        END { exit !(NR && !bad && (want == "vacant" ? seen == 0 : seen == 1 && matched == 1)) }
    ' /proc/self/mountinfo
}
if ! check_mount_state vacant; then
    echo "tidefs-preview: cannot confirm vacant mountpoint: $mnt" >&2
    exit 1
fi
AUTH="000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f"
store_tag=$(printf '%s' "$dev" | tr -dc 'A-Za-z0-9._-' | head -c 48)
[ -n "$store_tag" ] || store_tag=tidefs
pool_root="/store/tidefs-store-$store_tag"
device="$pool_root/device0.tidefs"
pool_name="xfstests-$store_tag"
mnt_tag=$(printf '%s' "$mnt" | tr -dc 'A-Za-z0-9._-' | head -c 48)
[ -n "$mnt_tag" ] || mnt_tag=mount
log_tag="$store_tag-$mnt_tag-$$"
helper_log="/tmp/tidefs-preview-$log_tag.log"
mount_log="/tmp/tidefs-mount-$log_tag.log"
pid_file="/tmp/tidefs-mount-$mnt_tag.pid"
{
    echo "tidefs-preview: dev=$dev"
    echo "tidefs-preview: mnt=$mnt"
    echo "tidefs-preview: device=$device"
    echo "tidefs-preview: pool=$pool_name"
    echo "tidefs-preview: mount_opts=$mount_opts"
    echo "tidefs-preview: mount_read_only=$mount_read_only"
    echo "tidefs-preview: mount_coherency=$mount_coherency"
    echo "tidefs-preview: mount_content_capacity_bytes=$mount_content_capacity_bytes"
    echo "tidefs-preview: mount_slow_request_diagnostics=$mount_slow_request_diagnostics"
    echo "tidefs-preview: mount_slow_request_ms=$mount_slow_request_ms"
    echo "tidefs-preview: mount_slow_request_report_ms=$mount_slow_request_report_ms"
    echo "tidefs-preview: mount_log=$mount_log"
} > "$helper_log"
mkdir -p "$pool_root"
if [ ! -f "$device" ]; then
    truncate -s 2147483648 "$device"
    TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="$AUTH" \
      /bin/tidefsctl pool create --no-mount "$pool_name" --file-devices --devices "$device" \
      >>"$mount_log" 2>&1
fi
TIDEFS_FUSE_SLOW_REQUEST_DIAGNOSTICS="$mount_slow_request_diagnostics" \
TIDEFS_FUSE_SLOW_REQUEST_MS="$mount_slow_request_ms" \
TIDEFS_FUSE_SLOW_REQUEST_REPORT_MS="$mount_slow_request_report_ms" \
TIDEFS_ROOT_AUTHENTICATION_KEY_HEX="$AUTH" \
setsid /bin/tidefsctl pool import "$pool_name" --foreground --exit-on-unmount --mountpoint "$mnt" --devices "$device" \
    --fs-name "$dev" \
    --coherency "$mount_coherency" \
    --writeback-cache \
    --content-capacity-bytes "$mount_content_capacity_bytes" \
    --options "$mount_opts" \
    $mount_read_only \
    >"$mount_log" 2>&1 &
mount_pid=$!
echo "$mount_pid" > "$pid_file"
echo "tidefs-preview: mount_pid=$mount_pid" >> "$helper_log"
report_mount_failure() {
    reason="$1"
    echo "tidefs-preview: $reason dev=$dev mnt=$mnt device=$device mount_pid=$mount_pid" >> "$helper_log"
    echo "tidefs-preview: $reason dev=$dev mnt=$mnt device=$device mount_pid=$mount_pid" >&2
    echo "--- tidefs-preview helper log: $helper_log ---" >&2
    tail -80 "$helper_log" >&2 2>/dev/null || true
    echo "--- tidefs mount log: $mount_log ---" >&2
    tail -120 "$mount_log" >&2 2>/dev/null || true
}
requested_mode=rw
[ -z "$mount_read_only" ] || requested_mode=ro
for i in $(seq 30); do
    if grep -q "Mounted TideFS" "$mount_log" 2>/dev/null; then
        if ! kill -0 "$mount_pid" 2>/dev/null || ! check_mount_state "$requested_mode"; then
            report_mount_failure "no live owner with the expected $requested_mode FUSE mount after readiness"
            exit 1
        fi
        echo "tidefs-preview: mounted after $i seconds" >> "$helper_log"
        exit 0
    fi
    if grep -q "FUSE VFS mount failed" "$mount_log" 2>/dev/null; then
        report_mount_failure "mount owner refused mount"
        exit 1
    fi
    if ! kill -0 "$mount_pid" 2>/dev/null; then
        report_mount_failure "mount owner exited before mount"
        exit 1
    fi
    sleep 1
done
report_mount_failure "mount timed out"
kill "$mount_pid" 2>/dev/null || true
exit 1
MOUNTHELPER
    chmod +x "$RUN_DIR/bin/tidefs-preview"
    ln -sf tidefs-preview "$RUN_DIR/bin/mount.fuse" 2>/dev/null || true
    mkdir -p "$RUN_DIR/sbin"
    ln -sf /bin/tidefs-preview "$RUN_DIR/sbin/mount.fuse" 2>/dev/null || true
    mkdir -p "$RUN_DIR/usr/sbin"
    ln -sf /bin/tidefs-preview "$RUN_DIR/usr/sbin/mount.fuse" 2>/dev/null || true
    mkdir -p "$RUN_DIR/etc"
    touch "$RUN_DIR/etc/fstab"

    # Copy xfstests-check binary (if available from nixpkgs xfstests)
    if [ -f "$XFSTESTS_BIN" ]; then
      cp "$XFSTESTS_BIN" "$RUN_DIR/bin/xfstests-check"
      chmod +x "$RUN_DIR/bin/xfstests-check"
    fi

    # Copy shared libraries
    for lib in $TIDEFSCTL_LIBS $XFSTESTS_LIBS; do
      if [ -f "$lib" ]; then
        copy_nix_store_file "$lib" 0 2>/dev/null || true
        cp "$lib" "$RUN_DIR/usr/lib/" 2>/dev/null || true
      fi
    done

    # Copy the dynamic linker for tidefsctl.
    LD_SO=$(ldd_runtime_paths "$TIDEFSCTL" | grep '/ld-linux' | head -1 || true)
    if [ -n "$LD_SO" ] && [ -f "$LD_SO" ]; then
      cp "$LD_SO" "$RUN_DIR/lib/" 2>/dev/null || true
      chmod +x "$RUN_DIR/lib/$(basename "$LD_SO")" 2>/dev/null || true
    fi

    # Copy the glibc dynamic linker and essential shared libraries to
    # the exact Nix store path that the busybox and tidefsctl ELF headers expect.
    # GLIBC_LIB is interpolated at Nix build time (e.g. /nix/store/...-glibc-.../lib).
    if [ -n "$GLIBC_LIB" ] && [ -d "$GLIBC_LIB" ]; then
      NIX_LD_DIR="$RUN_DIR/$GLIBC_LIB"
      ensure_run_dir "$NIX_LD_DIR"
      for f in ld-linux-x86-64.so.2 libm.so.6 libc.so.6 libresolv.so.2 libpthread.so.0 libdl.so.2 libutil.so.1 librt.so.1; do
        if [ -f "$GLIBC_LIB/$f" ]; then
          cp "$GLIBC_LIB/$f" "$NIX_LD_DIR/" 2>/dev/null || true
          chmod +x "$NIX_LD_DIR/$f" 2>/dev/null || true
        fi
      done
      echo "  Copied glibc ld + libs from $GLIBC_LIB to $NIX_LD_DIR/"
    else
      echo "  WARNING: GLIBC_LIB not set; busybox/tidefsctl may fail to start"
    fi

    # Copy fuse.ko if available. Compressed modules are expanded while the
    # initrd is built so the tiny guest can use busybox insmod directly.
    if [ "$FUSE_KO_AVAILABLE" -eq 1 ]; then
      case "$FUSE_KO" in
        *.xz)
          "$XZ_BIN" -dc "$FUSE_KO" > "$RUN_DIR/lib/modules/fuse.ko"
          ;;
        *)
          cp "$FUSE_KO" "$RUN_DIR/lib/modules/fuse.ko"
          ;;
      esac
    fi

    # ── Copy bash (extract shebang from xfstests-check) ───────────────
    XFSTESTS_SHEBANG_BASH=""
    if [ -f "$XFSTESTS_BIN" ]; then
      XFSTESTS_SHEBANG_BASH=$(head -1 "$XFSTESTS_BIN" 2>/dev/null | sed "s/^#!//" | tr -d "
" || true)
    fi
    if [ -n "$XFSTESTS_SHEBANG_BASH" ] && [ -f "$XFSTESTS_SHEBANG_BASH" ]; then
      copy_nix_store_file "$XFSTESTS_SHEBANG_BASH" 1
      ln -sf "$XFSTESTS_SHEBANG_BASH" "$RUN_DIR/bin/bash" 2>/dev/null || true
    elif [ -f "$BASH_BIN" ]; then
      copy_nix_store_file "$BASH_BIN" 1
      ln -sf "$BASH_BIN" "$RUN_DIR/bin/bash" 2>/dev/null || true
    fi
    if [ -d "$XFSTESTS_LIB" ]; then
      grep -Rho '^#! */nix/store/[^ ]*/bin/[^ ]*bash[^ ]*' "$XFSTESTS_LIB" "$XFSTESTS_BIN" 2>/dev/null \
        | sed 's/^#! *//' \
        | sort -u \
        | while read -r bash_path; do
          [ -f "$bash_path" ] || continue
          copy_nix_store_file "$bash_path" 1
          copy_ldd_runtime_deps "$bash_path"
        done
    fi

    # ── Copy xfstests lib ─────────────────────────────────────────────
    staged_suite="$RUN_DIR/$XFSTESTS_LIB"
    ensure_run_dir "$staged_suite"
    if ! cp -R --preserve=mode --no-preserve=ownership "$XFSTESTS_LIB"/. "$staged_suite/"; then
      echo "ERROR: could not stage xfstests package in $staged_suite; no guest started" >&2
      exit 2
    fi
    find "$staged_suite" -type d -exec chmod u+w {} +
    required_exes=(check)
    need_python_observer=0
    for row in $TEST_LIST; do
      case "$row" in
        generic/003)
          need_python_observer=1
          required_exes+=(tests/generic/003 src/tidefs-observe-atime src/tidefs-check-atime src/mount_witness.py)
          refs=(tests/generic/003.out) ;;
        generic/004) need_python_observer=1; continue ;;
        generic/007)
          required_exes+=(tests/generic/007 src/nametest src/tidefs-check-nametest)
          refs=(tests/generic/007.out tests/generic/007.choices) ;;
        generic/008)
          need_python_observer=1
          required_exes+=(tests/generic/008 src/tidefs-strace src/tidefs-check-zerorange src/mount_witness.py)
          refs=(tests/generic/008.out) ;;
        generic/009)
          need_python_observer=1
          required_exes+=(tests/generic/009 src/tidefs-capture-extentmap src/tidefs-check-extentmap src/mount_witness.py)
          refs=(tests/generic/009.out) ;;
        generic/012)
          need_python_observer=1
          required_exes+=(tests/generic/012 src/tidefs-strace src/tidefs-capture-collapse src/tidefs-check-collapse src/mount_witness.py)
          refs=(tests/generic/012.out) ;;
        *) continue ;;
      esac
      for ref in "''${refs[@]}"; do
        if [ ! -f "$staged_suite/$ref" ] || [ ! -s "$staged_suite/$ref" ]; then
          echo "ERROR: staged xfstests package lacks $ref" >&2
          exit 2
        fi
      done
    done
    for exe in "''${required_exes[@]}"; do
      if [ ! -f "$staged_suite/$exe" ] || [ ! -s "$staged_suite/$exe" ] || [ ! -x "$staged_suite/$exe" ]; then
        echo "ERROR: staged xfstests package lacks executable $exe" >&2
        exit 2
      fi
    done
    echo "  Collecting xfstests helper library dependencies..."
    for helper_root in "$XFSTESTS_LIB/src" "$XFSTESTS_LIB/ltp"; do
      [ -d "$helper_root" ] || continue
      find "$helper_root" -maxdepth 2 -type f -perm -0100 -print 2>/dev/null | while read -r helper; do
        ldd_runtime_paths "$helper" | while read -r lib; do
          [ -f "$lib" ] || continue
          copy_nix_store_file "$lib" 0 2>/dev/null || true
          cp -f "$lib" "$RUN_DIR/usr/lib/" 2>/dev/null || true
        done
      done
    done

    # ── Create custom xfstests-check wrapper ──────────────────────────
    if [ -f "$XFSTESTS_BIN" ]; then
      rm -f "$RUN_DIR/bin/xfstests-check"
      cat > "$RUN_DIR/bin/xfstests-check" << 'XFWRAP'
#!/bin/bash
set -e
export RESULT_BASE="''${RESULT_BASE:-$(pwd)/results}"
dir=$(mktemp -d -p /tmp xfstests.XXXXXX)
trap "rm -rf $dir" EXIT
chmod a+rx "$dir"
cd "$dir"
for f in $(cd ${xfstests}/lib/xfstests && echo *); do
  if [ "$f" = tests ] || [ "$f" = common ]; then
    cp -R ${xfstests}/lib/xfstests/$f $f
    chmod -R u+w $f
  else
    ln -s ${xfstests}/lib/xfstests/$f $f 2>/dev/null || true
  fi
done
cat > local.config << EOF
MOUNT_PROG=/bin/mount
FSTYP=fuse
TEST_DEV=''${TEST_DEV:-tidefs-xfstests-test}
TEST_DIR=''${TEST_DIR:-/mnt/tidefs/xfstests-test}
SCRATCH_DEV=''${SCRATCH_DEV:-tidefs-xfstests-scratch}
SCRATCH_MNT=''${SCRATCH_MNT:-/mnt/tidefs/xfstests-scratch}
EOF
echo "xfstests-wrapper: pwd=$PWD result_base=$RESULT_BASE args=$*" >&2
ls -l ./check local.config >&2
export PATH=/bin:/usr/bin:$PATH
set +e
if [ "''${TIDEFS_XFSTESTS_TRACE:-0}" = "1" ]; then
  /bin/bash -x ./check "$@"
else
  ./check "$@"
fi
rc=$?
set -e
echo "xfstests-wrapper: check exit=$rc" >&2
exit "$rc"
XFWRAP
      chmod +x "$RUN_DIR/bin/xfstests-check"
    fi

    # ── Copy perl ─────────────────────────────────────────────────────
    if [ -f "$PERL_BIN" ]; then
      copy_nix_store_file "$PERL_BIN" 1
      ln -sf "$PERL_BIN" "$RUN_DIR/bin/perl" 2>/dev/null || true
      copy_ldd_runtime_deps "$PERL_BIN"
    fi

    # ── Copy bc ──────────────────────────────────────────────────────
    if [ -f "$BC_BIN" ]; then
      copy_nix_store_file "$BC_BIN" 1
      ln -sf "$BC_BIN" "$RUN_DIR/bin/bc" 2>/dev/null || true
      copy_ldd_runtime_deps "$BC_BIN"
    fi

    # ── Copy xfs_io ──────────────────────────────────────────────────
    if [ -f "$XFSIO_BIN" ]; then
      copy_nix_store_file "$XFSIO_BIN" 1
      ln -sf "$XFSIO_BIN" "$RUN_DIR/bin/xfs_io" 2>/dev/null || true
      copy_ldd_runtime_deps "$XFSIO_BIN"
    fi

    # ── Copy GNU readlink (needed for readlink -e) ───────────────────
    if [ -f "$READLINK_BIN" ]; then
      copy_nix_store_file "$READLINK_BIN" 1
      rm -f "$RUN_DIR/bin/readlink"
      ln -sf "$READLINK_BIN" "$RUN_DIR/bin/readlink" 2>/dev/null || true
      copy_ldd_runtime_deps "$READLINK_BIN"
    fi

    # ── Copy libgmp (needed by readlink, coreutils) ──────────────────
    if [ -d "$GMP_LIB" ]; then
      ensure_run_dir "$RUN_DIR/$GMP_LIB"
      for f in libgmp.so.10 libgmp.so; do
        [ -f "$GMP_LIB/$f" ] && cp "$GMP_LIB/$f" "$RUN_DIR/$GMP_LIB/" 2>/dev/null || true
      done
    fi

    # ── Copy coreutils df (busybox df lacks -T flag) ────────────────
    if [ -f "$DF_BIN" ]; then
      copy_nix_store_file "$DF_BIN" 1
      rm -f "$RUN_DIR/bin/df"
      ln -sf "$DF_BIN" "$RUN_DIR/bin/df" 2>/dev/null || true
      copy_ldd_runtime_deps "$DF_BIN"
    fi

    # ── Copy util-linux mount (supports FUSE helpers) ────────────────
    if [ -f "$MOUNT_BIN" ]; then
      copy_nix_store_file "$MOUNT_BIN" 1
      rm -f "$RUN_DIR/bin/mount"
      ln -sf "$MOUNT_BIN" "$RUN_DIR/bin/mount.real" 2>/dev/null || true
      cat > "$RUN_DIR/bin/mount" << 'MOUNTWRAP'
#!/bin/sh
is_fuse=0
prev_t=0
for a in "$@"; do
    if [ "$prev_t" = "1" ]; then
        [ "$a" = "fuse" ] && is_fuse=1
        prev_t=0
        continue
    fi
    [ "$a" = "-t" ] && prev_t=1
done

if [ "$is_fuse" = "1" ]; then
    dev=""
    mnt=""
    # Normalize mount's spellings into one ordered -o list. The helper,
    # not this wrapper, decides which options to use and which wins.
    opts=""
    while [ "$#" -gt 0 ]; do
        case "$1" in
            -t) shift 2 ;;
            -o|--options)
                shift
                [ "$#" -gt 0 ] || exit 1
                opts="$opts,$1"
                shift
                ;;
            -o*)
                opts="$opts,''${1#-o}"
                shift
                ;;
            --options=*) opts="$opts,''${1#*=}"; shift ;;
            -r|--read-only) opts="$opts,ro"; shift ;;
            -w|--read-write|--rw) opts="$opts,rw"; shift ;;
            -*) shift ;;
            *)
                if [ -z "$dev" ]; then
                    dev="$1"
                elif [ -z "$mnt" ]; then
                    mnt="$1"
                fi
                shift
                ;;
        esac
    done
    [ -n "$dev" ] && [ -n "$mnt" ] || exit 1
    exec /bin/tidefs-preview "$dev" "$mnt" -o "$opts"
fi

exec /bin/mount.real "$@"
MOUNTWRAP
      chmod +x "$RUN_DIR/bin/mount"
      copy_ldd_runtime_deps "$MOUNT_BIN"
    fi

    # ── Copy findmnt (xfstests common/rc needs it) ───────────────────
    if [ -f "$FINDMNT_BIN" ]; then
      copy_nix_store_file "$FINDMNT_BIN" 1
      ln -sf "$FINDMNT_BIN" "$RUN_DIR/bin/findmnt" 2>/dev/null || true
      rm -f "$RUN_DIR/bin/umount"
      cat > "$RUN_DIR/bin/umount" << 'UMOUNTWRAP'
#!/bin/sh
wait_for_tidefs_mount_exit() {
    target="$1"
    target_tag=$(printf '%s' "$target" | tr -dc 'A-Za-z0-9._-' | head -c 48)
    [ -n "$target_tag" ] || target_tag=mount
    pid_file="/tmp/tidefs-mount-$target_tag.pid"
    [ -f "$pid_file" ] || return 0
    pid=$(cat "$pid_file" 2>/dev/null || true)
    case "$pid" in
        ""|*[!0-9]*) return 0 ;;
    esac
    for i in $(seq 30); do
        if ! kill -0 "$pid" 2>/dev/null; then
            rm -f "$pid_file"
            return 0
        fi
        sleep 1
    done
    return 1
}

if [ "$#" -eq 1 ]; then
    case "$1" in
        tidefs-xfstests-*)
            target=$(/bin/findmnt -rncv -S "$1" -o TARGET 2>/dev/null | /bin/head -1)
            if [ -n "$target" ]; then
                /bin/busybox umount "$target"
                rc=$?
                [ "$rc" -eq 0 ] && wait_for_tidefs_mount_exit "$target" >/dev/null 2>&1
                exit "$rc"
            fi
            ;;
        /*)
            target="$1"
            /bin/busybox umount "$target"
            rc=$?
            [ "$rc" -eq 0 ] && wait_for_tidefs_mount_exit "$target" >/dev/null 2>&1
            exit "$rc"
            ;;
    esac
fi
exec /bin/busybox umount "$@"
UMOUNTWRAP
      chmod +x "$RUN_DIR/bin/umount"
      copy_ldd_runtime_deps "$FINDMNT_BIN"
    fi

    # ── Copy xfstests guest command dependencies ─────────────────────
    # BusyBox applets lack some GNU options, and several generic tests call
    # these tools directly. Keep them as exact Nix-store binaries with /bin
    # symlinks so the guest PATH can find them.
    copy_runtime_binary "$TIMEOUT_BIN" timeout
    copy_runtime_binary "$MV_BIN" mv
    copy_runtime_binary "$RM_BIN" rm
    copy_runtime_binary "${pkgs.coreutils}/bin/stat" stat
    copy_runtime_binary "$TRUNCATE_BIN" truncate
    copy_runtime_binary "$MD5SUM_BIN" md5sum
    copy_runtime_binary "$CHMOD_BIN" chmod
    copy_runtime_binary "$GAWK_BIN" awk
    copy_runtime_binary "$OD_BIN" od
    copy_runtime_binary "$TAC_BIN" tac
    copy_runtime_binary "$TAR_BIN" tar
    copy_runtime_binary "$ATTR_BIN" attr
    copy_runtime_binary "$GETFATTR_BIN" getfattr
    copy_runtime_binary "$SETFATTR_BIN" setfattr
    copy_runtime_binary "$CHACL_BIN" chacl
    copy_runtime_binary "$GETFACL_BIN" getfacl
    copy_runtime_binary "$SETFACL_BIN" setfacl
    copy_runtime_binary "$FIO_BIN" fio

    # ── Init script: FUSE xfstests validation matrix ─────────────────────

    cat > "$RUN_DIR/init" << 'INITSCRIPT'
#!/bin/sh
export PATH=/bin
export LD_LIBRARY_PATH=/usr/lib:/lib

/bin/busybox mount -t proc proc /proc
/bin/busybox mount -t sysfs sysfs /sys
/bin/busybox mount -t devtmpfs devtmpfs /dev

echo "=== TideFS FUSE xfstests Validation ==="
echo "kernel_version=$(uname -r)"
echo "timestamp=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo ""

PANIC_ON_WARN=__PANIC_ON_WARN_MODE__
set_kernel_knob() {
    knob_path="$1"
    knob_value="$2"
    knob_name=$(basename "$knob_path")
    if [ -e "$knob_path" ]; then
        if echo "$knob_value" > "$knob_path" 2>/dev/null; then
            echo "kernel_knob $knob_name=$(cat "$knob_path" 2>/dev/null || echo "$knob_value")"
        else
            echo "kernel_knob $knob_name=unavailable"
        fi
    fi
}
if [ "$PANIC_ON_WARN" = "1" ]; then
    echo "kernel_debug: enabling panic-on-warning and broad warning/panic knobs"
    set_kernel_knob /proc/sys/kernel/panic_on_warn 1
    set_kernel_knob /proc/sys/kernel/panic_on_oops 1
    set_kernel_knob /proc/sys/kernel/hung_task_panic 1
    set_kernel_knob /proc/sys/kernel/hung_task_timeout_secs 60
    set_kernel_knob /proc/sys/kernel/hung_task_check_interval_secs 15
    set_kernel_knob /proc/sys/kernel/hung_task_warnings -1
    set_kernel_knob /proc/sys/kernel/hung_task_all_cpu_backtrace 1
    set_kernel_knob /proc/sys/kernel/softlockup_panic 1
    set_kernel_knob /proc/sys/kernel/hardlockup_panic 1
    set_kernel_knob /proc/sys/kernel/softlockup_all_cpu_backtrace 1
    set_kernel_knob /proc/sys/kernel/hardlockup_all_cpu_backtrace 1
    set_kernel_knob /proc/sys/kernel/panic_on_rcu_stall 1
    set_kernel_knob /proc/sys/kernel/max_rcu_stall_to_panic 1
    set_kernel_knob /proc/sys/kernel/panic_print 63
    set_kernel_knob /proc/sys/kernel/warn_limit 0
    set_kernel_knob /proc/sys/kernel/traceoff_on_warning 0
    echo ""
fi

PASSED=0
FAILED=0
BLOCKED=0
SKIPPED=0
UNSUPPORTED=0

# Start records on a new serial line even after unterminated test output.
pass()    { printf '\nTIDEFS-ROW PASS: %s\n' "$1"; PASSED=$((PASSED + 1)); }
fail()    { printf '\nTIDEFS-ROW FAIL: %s -- %s\n' "$1" "$2"; FAILED=$((FAILED + 1)); }
blocked() { printf '\nTIDEFS-ROW BLOCKED: %s -- %s\n' "$1" "$2"; BLOCKED=$((BLOCKED + 1)); }
skip()    { printf '\nTIDEFS-ROW SKIP: %s -- %s\n' "$1" "$2"; SKIPPED=$((SKIPPED + 1)); }
unsupported() { printf '\nTIDEFS-ROW UNSUPPORTED: %s -- %s\n' "$1" "$2"; UNSUPPORTED=$((UNSUPPORTED + 1)); }
classify_notrun() {
    reason_lc=$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]')
    case "$reason_lc" in
        *"not supported"*|*"unsupported"*|*"no support"*|*"does not support"*|*"requires a scratch device"*|*"scratch device"*|*"no scratch"*|*"old kernel/wrong fs"*|*"wrong fs"*)
            echo unsupported
            ;;
        *)
            echo skip
            ;;
    esac
}

MNT=/mnt/tidefs
RESULTS=/tmp/xfstests-results
SANITY_TIMEOUT=__XFSTESTS_PER_TEST_TIMEOUT__
case "$SANITY_TIMEOUT" in
    ""|*[!0-9]*) SANITY_TIMEOUT=180 ;;
esac

terminate_guest_process_tree() {
    tree_pid="$1"
    signal="$2"
    case "$tree_pid" in
        ""|*[!0-9]*) return 0 ;;
    esac
    for child_pid in $(pgrep -P "$tree_pid" 2>/dev/null || true); do
        terminate_guest_process_tree "$child_pid" "$signal"
    done
    kill "-$signal" "$tree_pid" 2>/dev/null || true
}

dump_guest_process_tree() {
    tree_pid="$1"
    tree_label="$2"
    case "$tree_pid" in
        ""|*[!0-9]*) return 0 ;;
    esac
    [ -d "/proc/$tree_pid" ] || return 0
    cmd=$(tr '\000' ' ' <"/proc/$tree_pid/cmdline" 2>/dev/null || true)
    state=$(sed -n 's/^State:[[:space:]]*//p' "/proc/$tree_pid/status" 2>/dev/null || true)
    wchan=$(cat "/proc/$tree_pid/wchan" 2>/dev/null || true)
    echo "process: owner=$tree_label pid=$tree_pid state=$state wchan=$wchan cmd=$cmd"
    if [ -d "/proc/$tree_pid/task" ]; then
        for task_dir in /proc/"$tree_pid"/task/[0-9]*; do
            [ -d "$task_dir" ] || continue
            tid="''${task_dir##*/}"
            comm=$(cat "$task_dir/comm" 2>/dev/null || true)
            task_state=$(sed -n 's/^State:[[:space:]]*//p' "$task_dir/status" 2>/dev/null || true)
            task_wchan=$(cat "$task_dir/wchan" 2>/dev/null || true)
            schedstat=$(cat "$task_dir/schedstat" 2>/dev/null || true)
            echo "thread: pid=$tree_pid tid=$tid comm=$comm state=$task_state wchan=$task_wchan schedstat=$schedstat"
        done
    fi
    for child_pid in $(pgrep -P "$tree_pid" 2>/dev/null || true); do
        dump_guest_process_tree "$child_pid" "$tree_label"
    done
}

dump_sanity_timeout_state() {
    sanity_label="$1"
    echo "--- sanity timeout diagnostics for $sanity_label ---"
    echo "--- process table ---"
    ps 2>/dev/null || true
    echo "--- exact task-owned process trees ---"
    dump_guest_process_tree "''${sanity_pid:-}" "sanity-$sanity_label"
    sanity_mount_tag=$(printf '%s' "$MNT" | tr -dc 'A-Za-z0-9._-' | head -c 48)
    [ -n "$sanity_mount_tag" ] || sanity_mount_tag=mount
    sanity_mount_pid=$(cat "/tmp/tidefs-mount-$sanity_mount_tag.pid" 2>/dev/null || true)
    dump_guest_process_tree "$sanity_mount_pid" "tidefs-mount-$MNT"
    echo "--- mount table ---"
    grep -E 'tidefs|fuse' /proc/mounts 2>/dev/null || true
    echo "--- open fds under TideFS mount ---"
    for proc_dir in /proc/[0-9]*; do
        [ -d "$proc_dir/fd" ] || continue
        pid="''${proc_dir#/proc/}"
        cmd=$(tr '\000' ' ' <"$proc_dir/cmdline" 2>/dev/null || true)
        for fd in "$proc_dir"/fd/*; do
            target=$(readlink "$fd" 2>/dev/null || true)
            case "$target" in
                "$MNT"*)
                    echo "open-fd: pid=$pid fd=$(basename "$fd") target=$target cmd=$cmd"
                    ;;
            esac
        done
    done
    echo "--- TideFS helper logs ---"
    if find /tmp -maxdepth 1 -type f \( -name 'tidefs-preview-*.log' -o -name 'tidefs-mount-*.log' -o -name 'mount-helper.log' \) -print | sort | grep . >/tmp/tidefs-sanity-log-files; then
        while read -r f; do
            echo "helper-log: $f"
            echo "helper-log-bytes=$(wc -c <"$f" 2>/dev/null || true)"
            grep -a "tidefs-diagnostic" "$f" 2>/dev/null || true
            tail -200 "$f" 2>/dev/null || true
        done </tmp/tidefs-sanity-log-files
    else
        echo "(none)"
    fi
}

run_sanity_step_bounded() {
    sanity_label="$1"
    shift
    sanity_timeout="$((SANITY_TIMEOUT / 3))"
    [ "$sanity_timeout" -ge 20 ] || sanity_timeout=20
    [ "$sanity_timeout" -le 60 ] || sanity_timeout=60
    "$@" &
    sanity_pid=$!
    elapsed=0
    while kill -0 "$sanity_pid" 2>/dev/null; do
        if [ "$elapsed" -ge "$sanity_timeout" ]; then
            dump_sanity_timeout_state "$sanity_label"
            terminate_guest_process_tree "$sanity_pid" TERM
            sleep 2
            terminate_guest_process_tree "$sanity_pid" KILL
            return 124
        fi
        sleep 1
        elapsed=$((elapsed + 1))
    done
    wait "$sanity_pid"
}

STORE_DEV=""
for candidate in /dev/vda /dev/sda /dev/hda; do
    for _wait in $(seq 20); do
        [ -b "$candidate" ] && break
        sleep 1
    done
    if [ -b "$candidate" ]; then
        STORE_DEV="$candidate"
        break
    fi
done
if [ -n "$STORE_DEV" ] && /bin/busybox mount -t ext4 "$STORE_DEV" /store 2>/tmp/store-mount.err; then
    pass "store_mount"
    df -h /store 2>/dev/null || true
else
    if [ -n "$STORE_DEV" ]; then
        fail "store_mount" "$(cat /tmp/store-mount.err 2>/dev/null || echo "could not mount $STORE_DEV on /store")"
    else
        fail "store_mount" "no /store block device among /dev/vda /dev/sda /dev/hda"
    fi
fi

# ── Phase 0: FUSE kernel module ──────────────────────────────────────
echo "--- Phase 0: FUSE kernel support ---"

FUSE_KERNEL_READY=0
FUSE_READY=0
if [ -f /lib/modules/fuse.ko ]; then
    if insmod /lib/modules/fuse.ko 2>/tmp/fuse_insmod.err; then
        pass "fuse_module_load"
        FUSE_KERNEL_READY=1
    elif [ -d /sys/module/fuse ] || grep -qw fuse /proc/filesystems 2>/dev/null; then
        pass "fuse_builtin"
        FUSE_KERNEL_READY=1
    else
        fail "fuse_module_load" "$(cat /tmp/fuse_insmod.err)"
    fi
elif [ -d /sys/module/fuse ] || grep -qw fuse /proc/filesystems 2>/dev/null; then
    pass "fuse_builtin"
    FUSE_KERNEL_READY=1
else
    blocked "fuse_module_load" "fuse.ko not staged and built-in FUSE not detected"
fi

if [ "$FUSE_KERNEL_READY" -eq 1 ]; then
    # Create /dev/fuse if devtmpfs did not provide it.
    if [ ! -e /dev/fuse ]; then
        mknod /dev/fuse c 10 229 2>/dev/null || true
    fi

    if [ -e /dev/fuse ]; then
        pass "fuse_device"
        FUSE_READY=1
    else
        blocked "fuse_device" "/dev/fuse not available"
    fi
else
    blocked "fuse_device" "FUSE kernel support unavailable"
fi

# ── Phase 1: Mount TideFS FUSE via mount helper ──────────────────────
echo ""
echo "--- Phase 1: Mount TideFS FUSE ---"

MOUNT_OWNER_PID=""
ROW_CLEANUP_FAILED=0
MOUNTED=0
if [ "$FUSE_READY" -eq 1 ]; then
    mkdir -p "$MNT"
    # Use the functional mount helper to mount on /mnt/tidefs.
    # This registers the mount with a source distinct from the xfstests
    # TEST_DEV/SCRATCH_DEV names, so xfstests source checks stay unambiguous.
    # The helper creates the Pool before starting its bounded 30-second mount
    # readiness check. Wait for that single readiness owner instead of racing
    # Pool creation with a second parent-side timeout.
    if /bin/tidefs-preview "$MNT" > /tmp/mount-helper.log 2>&1; then
        if mountpoint -q "$MNT" 2>/dev/null; then
            MOUNTED=1
        fi
    fi
    if [ "$MOUNTED" -eq 1 ]; then
        pass "fuse_mount"
        echo "  Mounted: $MNT"
        # Read the exact mount-owner PID recorded by the helper.
        MNT_TAG=$(printf '%s' "$MNT" | tr -dc 'A-Za-z0-9._-' | head -c 48)
        MOUNT_OWNER_PID=$(cat "/tmp/tidefs-mount-$MNT_TAG.pid" 2>/dev/null || true)
        [ -n "$MOUNT_OWNER_PID" ] && echo "  Mount owner PID: $MOUNT_OWNER_PID"
    else
        fail "fuse_mount" "mount helper did not produce a mounted filesystem: $(tail -40 /tmp/mount-helper.log 2>/dev/null)"
    fi
else
    blocked "fuse_mount" "/dev/fuse not available"
fi

# ── Phase 2: Basic filesystem sanity ─────────────────────────────────
echo ""
echo "--- Phase 2: Basic filesystem sanity ---"

SANITY_ABORTED=0
if [ "$MOUNTED" -eq 1 ]; then
    sanity_mkdir() { mkdir "$MNT/xfstests-test"; }
    sanity_write() { printf '%s\n' "hello_tidefs_xfstests" > "$MNT/xfstests-test/hello.txt"; }
    sanity_read() { cat "$MNT/xfstests-test/hello.txt" > /tmp/fs_sanity_read.out; }
    sanity_unlink() { rm "$MNT/xfstests-test/hello.txt"; }

    # Create a test directory
    if run_sanity_step_bounded "fs_sanity_mkdir" sanity_mkdir 2>/tmp/mkdir.err; then
        pass "fs_sanity_mkdir"
    elif [ "$?" -eq 124 ]; then
        SANITY_ABORTED=1
        fail "fs_sanity_mkdir" "timed out during bounded sanity step; diagnostics dumped"
    else
        fail "fs_sanity_mkdir" "$(cat /tmp/mkdir.err)"
    fi

    # Write a test file
    if [ "$SANITY_ABORTED" -ne 0 ]; then
        blocked "fs_sanity_write" "earlier sanity step timed out"
    elif run_sanity_step_bounded "fs_sanity_write" sanity_write 2>/tmp/write.err; then
        pass "fs_sanity_write"
    elif [ "$?" -eq 124 ]; then
        SANITY_ABORTED=1
        fail "fs_sanity_write" "timed out during bounded sanity step; diagnostics dumped"
    else
        fail "fs_sanity_write" "$(cat /tmp/write.err)"
    fi

    # Read it back
    if [ "$SANITY_ABORTED" -ne 0 ]; then
        blocked "fs_sanity_read" "earlier sanity step timed out"
    elif run_sanity_step_bounded "fs_sanity_read" sanity_read 2>/tmp/read.err; then
        CONTENT=$(cat /tmp/fs_sanity_read.out 2>/dev/null || true)
        if [ "$CONTENT" = "hello_tidefs_xfstests" ]; then
            pass "fs_sanity_read"
        else
            fail "fs_sanity_read" "expected 'hello_tidefs_xfstests', got '$CONTENT'"
        fi
    elif [ "$?" -eq 124 ]; then
        SANITY_ABORTED=1
        fail "fs_sanity_read" "timed out during bounded sanity step; diagnostics dumped"
    else
        fail "fs_sanity_read" "$(cat /tmp/read.err)"
    fi

    # Remove it
    if [ "$SANITY_ABORTED" -ne 0 ]; then
        blocked "fs_sanity_unlink" "earlier sanity step timed out"
    elif run_sanity_step_bounded "fs_sanity_unlink" sanity_unlink 2>/tmp/rm.err; then
        pass "fs_sanity_unlink"
    elif [ "$?" -eq 124 ]; then
        SANITY_ABORTED=1
        fail "fs_sanity_unlink" "timed out during bounded sanity step; diagnostics dumped"
    else
        fail "fs_sanity_unlink" "$(cat /tmp/rm.err)"
    fi
else
    for t in fs_sanity_mkdir fs_sanity_write fs_sanity_read fs_sanity_unlink; do
        blocked "$t" "filesystem not mounted"
    done
fi

# ── Phase 3: xfstests smoke subset ───────────────────────────────────
echo ""
echo "--- Phase 3: xfstests smoke subset ---"

if [ "$MOUNTED" -eq 1 ] && [ "$SANITY_ABORTED" -ne 0 ]; then
    blocked "xfstests_all" "filesystem sanity timed out before xfstests"
elif [ "$MOUNTED" -eq 1 ] && [ -x /bin/xfstests-check ]; then
    mkdir -p "$RESULTS"

    # Run xfstests with FUSE type
    # xfstests-check uses environment variables for configuration
    export FSTYP="fuse"
    export TIDEFS_CAPTURE_COMPANION=1 TIDEFS_CAPTURE_ATIME=1 TIDEFS_CAPTURE_SYMLINKS=1 TIDEFS_CAPTURE_PERMNAME=1 TIDEFS_CAPTURE_NAMETEST=1 TIDEFS_CAPTURE_ZERORANGE=1 TIDEFS_CAPTURE_EXTENTMAP=1 TIDEFS_CAPTURE_DBRECORDS=1 TIDEFS_CAPTURE_DIRSTRESS=1 TIDEFS_CAPTURE_COLLAPSE=1 TIDEFS_CAPTURE_FSSTRESS=1
    export TEST_DEV="tidefs-xfstests-test"
    export TEST_DIR="$MNT/xfstests-test"
    export SCRATCH_DEV="tidefs-xfstests-scratch"
    export SCRATCH_MNT="$MNT/xfstests-scratch"
    export RESULT_BASE="$RESULTS"
    export TIDEFS_XFSTESTS_TRACE=__XFSTESTS_TRACE__
    FOCUSED_TESTS=__XFSTESTS_FOCUSED_TESTS__
    PER_TEST_TIMEOUT=__XFSTESTS_PER_TEST_TIMEOUT__
    GENERIC_013_TIMEOUT=__XFSTESTS_GENERIC_013_TIMEOUT__
    ACTIVE_TEST_TIMEOUT="$PER_TEST_TIMEOUT"
    case "$PER_TEST_TIMEOUT" in
        ""|*[!0-9]*) PER_TEST_TIMEOUT=180 ;;
    esac
    case "$GENERIC_013_TIMEOUT" in
        ""|*[!0-9]*) GENERIC_013_TIMEOUT="$PER_TEST_TIMEOUT" ;;
    esac
    ACTIVE_XFSTESTS_PID=""
    ACTIVE_XFSTESTS_PGID=""

    cleanup_xfstests_test() {
        # Classify only the exact row mount. Never traverse a nested mount,
        # detach another source, or delete a store still mounted elsewhere.
        row_mount_state() {
            awk -v target="$1" -v source="$2" -v parent="$MNT" -v disk="$STORE_DEV" -v results="$RESULT_BASE" '
                BEGIN { store = "/store/tidefs-store-" source }
                NF < 10 || $(NF-3) != "-" { bad = 1; next }
                $5 == parent { parents++; if ($4 != "/" || $(NF-2) != "fuse" || $(NF-1) != "tidefs-xfstests-root") bad = 1 }
                $5 == "/store" { stores++; if ($4 != "/" || $(NF-2) != "ext4" || $(NF-1) != disk) bad = 1 }
                $5 == store || index($5, store "/") == 1 || $5 == results || index($5, results "/") == 1 { bad = 1 }
                index($5, target "/") == 1 { bad = 1 }
                $(NF-2) == "fuse" && $(NF-1) == source && $5 != target { bad = 1 }
                $5 == target { seen++; if ($4 != "/" || $(NF-2) != "fuse" || $(NF-1) != source) bad = 1 }
                END { if (bad || parents != 1 || stores != 1 || seen > 1) exit 1; print seen ? "mounted" : "vacant" }
            ' /proc/self/mountinfo
        }
        row_is_vacant() {
            state=$(row_mount_state "$1" "$2") && [ "$state" = vacant ]
        }
        unmount_row_path() {
            state=$(row_mount_state "$1" "$2") || return 1
            if [ "$state" = mounted ]; then
                timeout -k 5s 10s umount "$1" || return 1
            fi
            row_is_vacant "$1" "$2"
        }
        owner_stopped() {
            target_tag=$(printf '%s' "$1" | tr -dc 'A-Za-z0-9._-' | head -c 48)
            pid_file="/tmp/tidefs-mount-$target_tag.pid"
            [ ! -L "$pid_file" ] || return 1
            [ -e "$pid_file" ] || return 0
            [ -f "$pid_file" ] || return 1
            pid=$(cat "$pid_file") || return 1
            case "$pid" in ""|0|1|*[!0-9]*) return 1 ;; esac
            # A busy or ambiguous owner is not permission to signal it or
            # discard its backing files. The caller has a cleanup deadline.
            for i in 1 2 3; do
                [ -d "/proc/$pid" ] || return 0
                sleep 1
            done
            [ ! -d "/proc/$pid" ]
        }
        cleanup_mount_dir() {
            [ ! -e "$1" ] || rmdir "$1"
        }
        cleanup_tidefs_store() {
            store_tag=$(printf '%s' "$1" | tr -dc 'A-Za-z0-9._-' | head -c 48)
            [ "$store_tag" = "$1" ] && [ -n "$store_tag" ] || return 1
            row_store="/store/tidefs-store-$store_tag"
            [ ! -L "$row_store" ] || return 1
            [ -e "$row_store" ] || return 0
            [ -d "$row_store" ] || return 1
            rm -f "$row_store/device0.tidefs" && rmdir "$row_store"
        }
        unmount_row_path "$SCRATCH_MNT" "$SCRATCH_DEV" &&
            unmount_row_path "$TEST_DIR" "$TEST_DEV" &&
            owner_stopped "$SCRATCH_MNT" && owner_stopped "$TEST_DIR" &&
            row_is_vacant "$SCRATCH_MNT" "$SCRATCH_DEV" &&
            row_is_vacant "$TEST_DIR" "$TEST_DEV" || {
            echo "cleanup: cannot confirm both row mounts are gone and owners stopped; preserving stores and directories" >&2
            return 1
        }
        echo "cleanup: remove empty mounted test directories"
        cleanup_mount_dir "$TEST_DIR" || return 1
        cleanup_mount_dir "$SCRATCH_MNT" || return 1
        echo "cleanup: remove TideFS stores"
        cleanup_tidefs_store "$TEST_DEV" || return 1
        cleanup_tidefs_store "$SCRATCH_DEV" || return 1
        echo "cleanup: remove xfstests results"
        rm -rf "$RESULT_BASE" || return 1
        echo "cleanup: done"
    }

    dump_xfstests_test_state() {
        dump_test="$1"
        dump_result_base="$2"
        dump_test_log="$3"
        dump_xfstests_binary_cmp() {
            cmp_test="$1"
            cmp_result_base="$2"
            cmp_suffix="$3"
            for stem in "$cmp_result_base/$cmp_test" "$cmp_result_base/''${cmp_test#*/}"; do
                good="$stem.$cmp_suffix.good"
                bad="$stem.$cmp_suffix.bad"
                [ -f "$good" ] && [ -f "$bad" ] || continue
                echo "--- fsx binary compare $(basename "$good") vs $(basename "$bad") ---"
                echo "good-bytes=$(wc -c <"$good" 2>/dev/null || true) bad-bytes=$(wc -c <"$bad" 2>/dev/null || true)"
                first_line=$(cmp -l "$good" "$bad" 2>/dev/null | head -1 || true)
                if [ -z "$first_line" ]; then
                    echo "cmp: no byte differences reported"
                    continue
                fi
                first_byte=$(printf '%s\n' "$first_line" | awk '{print $1}')
                echo "first-difference: $first_line"
                case "$first_byte" in
                    ""|*[!0-9]*) continue ;;
                esac
                if [ "$first_byte" -gt 65 ]; then
                    skip=$((first_byte - 65))
                else
                    skip=0
                fi
                echo "--- good context offset=$skip ---"
                dd if="$good" bs=1 skip="$skip" count=256 2>/dev/null | od -Ax -tx1 -v || true
                echo "--- bad context offset=$skip ---"
                dd if="$bad" bs=1 skip="$skip" count=256 2>/dev/null | od -Ax -tx1 -v || true
            done
        }
        dump_tidefs_helper_logs() {
            helper_test="$1"
            if find /tmp -maxdepth 1 -type f \( -name 'tidefs-preview-*.log' -o -name 'tidefs-mount-*.log' -o -name 'mount-helper.log' \) -print | sort | grep . >/tmp/tidefs-helper-log-files; then
                while read -r f; do
                    echo "helper-log: $f"
                    echo "helper-log-bytes=$(wc -c <"$f" 2>/dev/null || true)"
                    grep -a "tidefs-diagnostic" "$f" 2>/dev/null || true
                    case "$f" in
                        *tidefs-mount-*)
                            echo "--- full mount-owner log for $helper_test: $f ---"
                            cat "$f" 2>/dev/null || true
                            ;;
                        *)
                            tail -160 "$f" 2>/dev/null || true
                            ;;
                    esac
                done </tmp/tidefs-helper-log-files
            else
                echo "(none)"
            fi
        }
        dump_process_threads() {
            inspect_pid="$1"
            inspect_label="$2"
            [ -d "/proc/$inspect_pid/task" ] || return 0
            echo "--- thread diagnostics for $inspect_label pid=$inspect_pid ---"
            for task_dir in /proc/"$inspect_pid"/task/[0-9]*; do
                [ -d "$task_dir" ] || continue
                tid="''${task_dir##*/}"
                comm=$(cat "$task_dir/comm" 2>/dev/null || true)
                state=$(sed -n 's/^State:[[:space:]]*//p' "$task_dir/status" 2>/dev/null || true)
                wchan=$(cat "$task_dir/wchan" 2>/dev/null || true)
                stat=$(cat "$task_dir/stat" 2>/dev/null || true)
                schedstat=$(cat "$task_dir/schedstat" 2>/dev/null || true)
                echo "thread: pid=$inspect_pid tid=$tid comm=$comm state=$state wchan=$wchan schedstat=$schedstat stat=$stat"
                if [ -r "$task_dir/stack" ]; then
                    echo "thread-stack: pid=$inspect_pid tid=$tid"
                    cat "$task_dir/stack" 2>/dev/null || true
                else
                    echo "thread-stack: pid=$inspect_pid tid=$tid unavailable"
                fi
            done
        }
        echo "--- timeout diagnostics for $dump_test ---"
        echo "--- process table ---"
        ps 2>/dev/null || true
        echo "--- exact task-owned xfstests and mount processes ---"
        if [ -n "$ACTIVE_XFSTESTS_PID" ]; then
            cmd=$(tr '\000' ' ' <"/proc/$ACTIVE_XFSTESTS_PID/cmdline" 2>/dev/null || true)
            dump_process_threads "$ACTIVE_XFSTESTS_PID" "xfstests-check $cmd"
        fi
        for diag_mount in "$MNT" "$TEST_DIR" "$SCRATCH_MNT"; do
            diag_tag=$(printf '%s' "$diag_mount" | tr -dc 'A-Za-z0-9._-' | head -c 48)
            [ -n "$diag_tag" ] || diag_tag=mount
            diag_pid=$(cat "/tmp/tidefs-mount-$diag_tag.pid" 2>/dev/null || true)
            case "$diag_pid" in
                ""|*[!0-9]*) continue ;;
            esac
            cmd=$(tr '\000' ' ' <"/proc/$diag_pid/cmdline" 2>/dev/null || true)
            dump_process_threads "$diag_pid" "mount-owner $diag_mount $cmd"
        done
        echo "--- mount table ---"
        grep -E 'tidefs|xfstests|fuse' /proc/mounts 2>/dev/null || true
        echo "--- open fds under xfstests mounts ---"
        for proc_dir in /proc/[0-9]*; do
            [ -d "$proc_dir/fd" ] || continue
            pid="''${proc_dir#/proc/}"
            cmd=$(tr '\000' ' ' <"$proc_dir/cmdline" 2>/dev/null || true)
            for fd in "$proc_dir"/fd/*; do
                target=$(readlink "$fd" 2>/dev/null || true)
                case "$target" in
                    "$TEST_DIR"*|"$SCRATCH_MNT"*|"$MNT"/xfstests-*)
                        echo "open-fd: pid=$pid fd=$(basename "$fd") target=$target cmd=$cmd"
                        ;;
                esac
            done
        done
        echo "--- result files for $dump_test ---"
        if find "$dump_result_base" -maxdepth 5 -type f -print 2>/dev/null | sort | grep . >/tmp/xfstests-result-files; then
            while read -r f; do
                echo "result-file: $f"
                head -80 "$f" 2>/dev/null || true
                echo "--- result-file tail: $f ---"
                tail -120 "$f" 2>/dev/null || true
            done </tmp/xfstests-result-files
        else
            echo "(none)"
        fi
        dump_xfstests_binary_cmp "$dump_test" "$dump_result_base" "0"
        echo "--- test log tail for $dump_test ---"
        tail -160 "$dump_test_log" 2>/dev/null || true
        echo "--- TideFS mount helper logs for $dump_test ---"
        dump_tidefs_helper_logs "$dump_test"
    }

    terminate_process_tree() {
        tree_pid="$1"
        signal="$2"
        case "$tree_pid" in
            ""|*[!0-9]*) return 0 ;;
        esac
        for child_pid in $(pgrep -P "$tree_pid" 2>/dev/null || true); do
            terminate_process_tree "$child_pid" "$signal"
        done
        kill "-$signal" "$tree_pid" 2>/dev/null || true
    }

    terminate_process_group() {
        process_group="$1"
        signal="$2"
        case "$process_group" in
            ""|*[!0-9]*|0|1) return 0 ;;
        esac
        kill "-$signal" "-$process_group" 2>/dev/null || true
    }

    run_dump_xfstests_test_state_bounded() {
        dump_label="$1"
        shift
        dump_timeout="$((PER_TEST_TIMEOUT / 3))"
        [ "$dump_timeout" -ge 20 ] || dump_timeout=20
        [ "$dump_timeout" -le 60 ] || dump_timeout=60
        dump_xfstests_test_state "$@" &
        dump_pid=$!
        elapsed=0
        while kill -0 "$dump_pid" 2>/dev/null; do
            if [ "$elapsed" -ge "$dump_timeout" ]; then
                echo "diagnostic timeout: $dump_label after ''${dump_timeout}s"
                terminate_process_tree "$dump_pid" TERM
                sleep 2
                terminate_process_tree "$dump_pid" KILL
                return 124
            fi
            sleep 1
            elapsed=$((elapsed + 1))
        done
        wait "$dump_pid" 2>/dev/null || true
        return 0
    }

    run_cleanup_xfstests_test_bounded() {
        cleanup_label="$1"
        cleanup_test="$2"
        cleanup_result_base="$3"
        cleanup_test_log="$4"
        cleanup_timeout="$((PER_TEST_TIMEOUT / 2))"
        [ "$cleanup_timeout" -ge 30 ] || cleanup_timeout=30
        cleanup_xfstests_test &
        cleanup_pid=$!
        elapsed=0
        while kill -0 "$cleanup_pid" 2>/dev/null; do
            if [ "$elapsed" -ge "$cleanup_timeout" ]; then
                echo "cleanup timeout: $cleanup_label after ''${cleanup_timeout}s"
                run_dump_xfstests_test_state_bounded "cleanup-$cleanup_label" "$cleanup_test" "$cleanup_result_base" "$cleanup_test_log" || true
                terminate_process_tree "$cleanup_pid" TERM
                sleep 2
                terminate_process_tree "$cleanup_pid" KILL
                return 124
            fi
            sleep 1
            elapsed=$((elapsed + 1))
        done
        wait "$cleanup_pid"
        return "$?"
    }

    xfstests_timeout_for() {
        case "$1" in
            generic/013)
                echo "$GENERIC_013_TIMEOUT"
                ;;
            *)
                echo "$PER_TEST_TIMEOUT"
                ;;
        esac
    }

    check_row_witness() {
        local checker=${xfstests}/lib/xfstests/src/tidefs-check-"$1"
        case "$1" in
            atime) set -- "$@" fuse "$SCRATCH_DEV" ;;
            zerorange|extentmap|collapse) set -- "$@" fuse "$TEST_DEV" "$TEST_DIR" ;;
        esac
        shift
        "$checker" "$@"
    }
    run_xfstests_check_bounded() {
        bounded_test="$1"
        bounded_result_base="$2"
        bounded_test_log="$3"
        setsid xfstests-check -fuse "$bounded_test" > "$bounded_test_log" 2>&1 &
        check_pid=$!
        ACTIVE_XFSTESTS_PID="$check_pid"
        ACTIVE_XFSTESTS_PGID="$check_pid"
        elapsed=0
        while kill -0 "$check_pid" 2>/dev/null; do
            if [ "$elapsed" -ge "$ACTIVE_TEST_TIMEOUT" ]; then
                run_dump_xfstests_test_state_bounded "timeout-$bounded_test" "$bounded_test" "$bounded_result_base" "$bounded_test_log" || true
                terminate_process_group "$ACTIVE_XFSTESTS_PGID" TERM
                sleep 2
                terminate_process_group "$ACTIVE_XFSTESTS_PGID" KILL
                wait "$check_pid" 2>/dev/null || true
                ACTIVE_XFSTESTS_PID=""
                ACTIVE_XFSTESTS_PGID=""
                return 124
            fi
            sleep 1
            elapsed=$((elapsed + 1))
        done
        if wait "$check_pid"; then
            check_rc=0
        else
            check_rc=$?
        fi
        # xfstests helpers inherit this dedicated process group. Stop any
        # exact descendants that survived their group leader.
        terminate_process_group "$ACTIVE_XFSTESTS_PGID" TERM
        sleep 1
        terminate_process_group "$ACTIVE_XFSTESTS_PGID" KILL
        ACTIVE_XFSTESTS_PID=""
        ACTIVE_XFSTESTS_PGID=""
        return "$check_rc"
    }

    # Run each test individually with per-test timeout
    TESTS_RUN=0
    TESTS_PASS=0

    for test in __XFSTESTS_TESTS__; do
        TESTS_RUN=$((TESTS_RUN + 1))
        test_id=$(printf '%s' "$test" | tr '/.' '__')
        export TEST_DEV="tidefs-xfstests-test-$test_id"
        export TEST_DIR="$MNT/xfstests-test-$test_id"
        export SCRATCH_DEV="tidefs-xfstests-scratch-$test_id"
        export SCRATCH_MNT="$MNT/xfstests-scratch-$test_id"
        export RESULT_BASE="$RESULTS/$test_id"

        # Run xfstests-check for this specific test
        # Bound each test so one stuck row cannot consume the whole VM run.
        # Run test with output visible on console for debugging
        echo "=== Running $test ==="
        if ! run_cleanup_xfstests_test_bounded "pre-$test" "$test" "$RESULT_BASE" /dev/null; then
            fail "xfstests_$test" "pre-test cleanup failed or timed out"
            ROW_CLEANUP_FAILED=1
            break
        fi
        if ! mkdir -p "$TEST_DIR" "$SCRATCH_MNT"; then
            blocked "xfstests_$test" "could not recreate per-test xfstests directories"
            continue
        fi
        if ! mkdir "$RESULT_BASE" || ! mkdir -p "$RESULT_BASE/$(dirname "$test")"; then
            blocked "xfstests_$test" "could not create fresh result directory"
            continue
        fi
        verified_pass=0
        TEST_LOG="$RESULT_BASE/''${test#*/}.log"
        ACTIVE_TEST_TIMEOUT=$(xfstests_timeout_for "$test")
        echo "xfstests timeout for $test: ''${ACTIVE_TEST_TIMEOUT}s"
        if run_xfstests_check_bounded "$test" "$RESULT_BASE" "$TEST_LOG"; then
            cat "$TEST_LOG"
            if grep -E "could not mount|test device.*not mounted" "$TEST_LOG" >/dev/null 2>&1; then
                blocked "xfstests_$test" "xfstests setup did not mount TideFS test device"
            elif [ -e "$RESULT_BASE/$test.out.bad" ] || [ -L "$RESULT_BASE/$test.out.bad" ]; then
                fail "xfstests_$test" "output mismatch despite zero exit"
            elif [ -e "$RESULT_BASE/$test.notrun" ] || [ -L "$RESULT_BASE/$test.notrun" ]; then
                notrun_file="$RESULT_BASE/$test.notrun"
                if [ -f "$notrun_file" ] && [ ! -L "$notrun_file" ] && grep -q '[^[:space:]]' "$notrun_file" &&
                    [ -f "$RESULT_BASE/check.log" ] && [ ! -L "$RESULT_BASE/check.log" ] &&
                    awk -v row="$test" -v expect=skip -f /etc/xfstests-single-pass.awk "$RESULT_BASE/check.log"; then
                    NOTRUN_DETAIL=$(head -c 240 "$notrun_file" | tr '\r\n' ' ')
                    if [ "$(classify_notrun "$NOTRUN_DETAIL")" = "unsupported" ]; then
                        unsupported "xfstests_$test" "$NOTRUN_DETAIL"
                    else
                        skip "xfstests_$test" "$NOTRUN_DETAIL"
                    fi
                else
                    blocked "xfstests_$test" "inconsistent xfstests skip evidence"
                fi
            elif grep -E '\[not run\]|No tests run' "$TEST_LOG" >/dev/null 2>&1; then
                blocked "xfstests_$test" "xfstests reported notrun without a row reason file"
            elif awk -v row="$test" -f /etc/xfstests-single-pass.awk "$RESULT_BASE/check.log"; then
                case "$test" in
                    generic/001|generic/002|generic/004) witness=companion ;;
                    generic/003) witness=atime ;;
                    generic/005) witness=symlinks ;;
                    generic/006) witness=permname ;;
                    generic/007) witness=nametest ;;
                    generic/008) witness=zerorange ;;
                    generic/009) witness=extentmap ;;
                    generic/010) witness=dbrecords ;;
                    generic/011) witness=dirstress ;;
                    generic/012) witness=collapse ;;
                    generic/013) witness=fsstress ;;
                    *) witness= ;;
                esac
                if [ -z "$witness" ]; then
                    verified_pass=1
                elif check_row_witness "$witness" "$RESULT_BASE/$test.$witness"; then
                    verified_pass=1
                else
                    case "$witness:$?" in
                        *:1) fail "xfstests_$test" "$witness observation disagrees with model" ;;
                        atime:3) blocked "xfstests_$test" "timestamps matched under ro,noatime; ro,strictatime not observed" ;;
                        *) blocked "xfstests_$test" "could not verify $witness evidence" ;;
                    esac
                fi
            else
                blocked "xfstests_$test" "missing or inconsistent single-row check.log"
            fi
        else
            RC=$?
            cat "$TEST_LOG" 2>/dev/null || true
            if [ "$RC" -eq 124 ]; then
                fail "xfstests_$test" "test timed out after ''${ACTIVE_TEST_TIMEOUT}s"
            elif [ "$RC" -eq 143 ]; then
                run_dump_xfstests_test_state_bounded "terminated-$test" "$test" "$RESULT_BASE" "$TEST_LOG" || true
                fail "xfstests_$test" "test terminated after ''${ACTIVE_TEST_TIMEOUT}s window"
            elif [ -f "$RESULT_BASE/$test.notrun" ] && [ ! -e "$RESULT_BASE/$test.out.bad" ]; then
                blocked "xfstests_$test" "skip evidence with nonzero check exit $RC"
            else
                # Capture failure details from the test output
                FAIL_DETAIL="exit_code=$RC"
                for f in \
                    "$RESULT_BASE/$test.full" \
                    "$RESULT_BASE/''${test#*/}.full" \
                    "$RESULT_BASE/$test.out.bad" \
                    "$RESULT_BASE/''${test#*/}.out.bad" \
                    "$TEST_LOG"; do
                    [ -f "$f" ] || continue
                    echo "--- $(basename "$f") ---"
                    head -80 "$f" 2>/dev/null || true
                    DETAIL_SNIPPET=$(head -c 200 "$f" 2>/dev/null || true)
                    if [ "$FAIL_DETAIL" = "exit_code=$RC" ] && [ -n "$DETAIL_SNIPPET" ]; then
                        FAIL_DETAIL="$FAIL_DETAIL output=$DETAIL_SNIPPET"
                    fi
                done
                echo "--- result files for $test ---"
                if find "$RESULT_BASE" -maxdepth 4 -type f -print | sort | grep . >/tmp/xfstests-result-files; then
                    while read -r f; do
                        echo "result-file: $f"
                        head -40 "$f" 2>/dev/null || true
                    done </tmp/xfstests-result-files
                else
                    echo "(none)"
                fi
                run_dump_xfstests_test_state_bounded "failure-$test" "$test" "$RESULT_BASE" "$TEST_LOG" || true
                fail "xfstests_$test" "$FAIL_DETAIL"
            fi
        fi
        if ! run_cleanup_xfstests_test_bounded "post-$test" "$test" "$RESULT_BASE" "$TEST_LOG"; then
            fail "xfstests_$test" "post-test cleanup failed or timed out"
            ROW_CLEANUP_FAILED=1
            break
        elif [ "$verified_pass" -eq 1 ]; then
            pass "xfstests_$test"
            TESTS_PASS=$((TESTS_PASS + 1))
        fi
    done

    echo "xfstests rows: $TESTS_RUN attempted, $TESTS_PASS verified"
    # Individual records distinguish failures, skips and missing evidence.
    if [ "$TESTS_RUN" -gt 0 ] && [ "$TESTS_PASS" -eq "$TESTS_RUN" ] && [ "$ROW_CLEANUP_FAILED" -eq 0 ]; then
        pass "xfstests_summary"
    fi

elif [ "$MOUNTED" -eq 1 ] && [ ! -x /bin/xfstests-check ]; then
    blocked "xfstests_all" "xfstests-check binary not available in VM"
else
    blocked "xfstests_all" "filesystem not mounted"
fi

# ── Phase 4: Tear-down ───────────────────────────────────────────────
echo ""
echo "--- Phase 4: Unmount and stop mount owner ---"

if [ "$ROW_CLEANUP_FAILED" -ne 0 ]; then
    blocked "unmount" "row cleanup failed; leaving mounts for guest shutdown"
elif [ "$MOUNTED" -eq 1 ]; then
    # Row cleanup did not fail. Let a normal unmount refuse a busy parent.
    if timeout -k 5s 20s umount "$MNT" 2>/tmp/um.err; then
        pass "unmount"
    else
        fail "unmount" "$(cat /tmp/um.err 2>/dev/null || echo "umount timed out")"
    fi
else
    blocked "unmount" "filesystem not mounted"
fi

# Verify and stop only the exact mount owner recorded by this task.
mount_owner_matches() {
    owner_pid="$1"
    owner_mount="$2"
    case "$owner_pid" in
        ""|*[!0-9]*) return 1 ;;
    esac
    owner_cmd=$(tr '\000' ' ' <"/proc/$owner_pid/cmdline" 2>/dev/null || true)
    case "$owner_cmd" in
        *"/bin/tidefsctl pool import "*" --foreground --exit-on-unmount --mountpoint $owner_mount "*) return 0 ;;
        *) return 1 ;;
    esac
}

if [ "$ROW_CLEANUP_FAILED" -ne 0 ]; then
    blocked "mount_owner_stop" "row cleanup failed; leaving owner for guest shutdown"
else
    for _wait in $(seq 10); do
        if [ -z "$MOUNT_OWNER_PID" ] || ! kill -0 "$MOUNT_OWNER_PID" 2>/dev/null; then
            break
        fi
        sleep 1
    done
    if [ -n "$MOUNT_OWNER_PID" ] && kill -0 "$MOUNT_OWNER_PID" 2>/dev/null; then
        if mount_owner_matches "$MOUNT_OWNER_PID" "$MNT"; then
            kill "$MOUNT_OWNER_PID" 2>/dev/null || true
            sleep 1
            if kill -0 "$MOUNT_OWNER_PID" 2>/dev/null && mount_owner_matches "$MOUNT_OWNER_PID" "$MNT"; then
                kill -9 "$MOUNT_OWNER_PID" 2>/dev/null || true
            fi
        else
            fail "mount_owner_stop" "recorded PID no longer belongs to this TideFS mount; left untouched"
        fi
    fi
    if [ -z "$MOUNT_OWNER_PID" ] || ! kill -0 "$MOUNT_OWNER_PID" 2>/dev/null; then
        pass "mount_owner_stop"
    elif mount_owner_matches "$MOUNT_OWNER_PID" "$MNT"; then
        fail "mount_owner_stop" "exact mount owner still running after teardown"
    fi
fi

# ── Validation Summary ──────────────────────────────────────────────────
echo ""
echo "=== FUSE xfstests Validation Summary ==="
echo "PASSED=$PASSED"
echo "FAILED=$FAILED"
echo "BLOCKED=$BLOCKED"
echo "UNSUPPORTED=$UNSUPPORTED"
echo "SKIPPED=$SKIPPED"
echo "timestamp=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "validation_tier=mounted-userspace"
echo "filesystem=fuse-xfstests"
echo "=== End ==="

if sync; then
    printf '\nTIDEFS_FUSE_XFSTESTS_DONE\n'
fi
sleep 1
poweroff -f

INITSCRIPT

    # ── Inject test list into init script ──────────────────────────────
    sed -i "s|__XFSTESTS_TESTS__|$TEST_LIST|g" "$RUN_DIR/init"
    sed -i "s|__ROOT_AUTH_KEY__|$ROOT_AUTH_KEY|g" "$RUN_DIR/init"
    sed -i "s|__XFSTESTS_TRACE__|$TRACE_XFSTESTS|g" "$RUN_DIR/init"
    sed -i "s|__XFSTESTS_FOCUSED_TESTS__|$FOCUSED_TESTS|g" "$RUN_DIR/init"
    sed -i "s|__XFSTESTS_PER_TEST_TIMEOUT__|$PER_TEST_TIMEOUT_SEC|g" "$RUN_DIR/init"
    sed -i "s|__XFSTESTS_GENERIC_013_TIMEOUT__|$GENERIC_013_TIMEOUT_SEC|g" "$RUN_DIR/init"
    sed -i "s|__PANIC_ON_WARN_MODE__|$PANIC_ON_WARN_MODE|g" "$RUN_DIR/init"

    chmod +x "$RUN_DIR/init"

    # ── Build initrd ───────────────────────────────────────────────────

    # Stage Python only for rows that use a Python observer.
    # Merge, don't replace, programs already staged for the rest of the guest.
    if [ "$need_python_observer" -eq 1 ]; then
      ${pkgs.rsync}/bin/rsync -rlpR --ignore-existing --chmod=Du+w \
        --files-from=${pkgs.closureInfo { rootPaths = [ pkgs.python3 ]; }}/store-paths / "$RUN_DIR/"
    fi

    (cd "$RUN_DIR" && find . -path ./initrd.img -prune -o -print | "$CPIO" -o -H newc 2>/dev/null) > "$RUN_DIR/initrd.img"

    echo "  Initrd prepared: $(du -h "$RUN_DIR/initrd.img" | cut -f1)"
    STORE_IMG="$RUN_DIR/store.img"
    "$TRUNCATE_BIN" -s "''${STORE_IMAGE_MB}M" "$STORE_IMG"
    "$MKFS_EXT4_BIN" -F -q -L tidefs-store "$STORE_IMG"
    echo "  Store image prepared: $(du -h "$STORE_IMG" | cut -f1) apparent=''${STORE_IMAGE_MB}M"
    echo ""

    # ── Run QEMU ──────────────────────────────────────────────────────

    VAL_LOG="$RUN_DIR/qemu-boot.log"
    QMP_SOCKET="/tmp/tidefs-fuse-xfstests-qmp-$$.sock"
    CRASHDUMP_FILE="$RUN_DIR/qemu-guest-memory.elf"
    CRASH_ANALYSIS="$RUN_DIR/crash-analysis.txt"
    CRASH_CMDS="$RUN_DIR/crash.cmds"

    KERNEL_APPEND="console=ttyS0 ignore_loglevel panic=30 oops=panic panic_on_oops=1"
    if [ "$PANIC_ON_WARN_MODE" = "1" ]; then
      KERNEL_APPEND="$KERNEL_APPEND panic_on_warn=1 hung_task_panic=1 hung_task_timeout_secs=60 softlockup_panic=1 hardlockup_panic=1 panic_on_rcu_stall=1 panic_print=0x3f"
    fi
    if [ "$CRASHDUMP_MODE" = "1" ]; then
      KERNEL_APPEND="$KERNEL_APPEND nokaslr"
    fi

    CRASHDUMP_CREATED=0
    capture_guest_crashdump() {
      reason="$1"
      [ "$CRASHDUMP_MODE" = "1" ] || return 0
      if [ ! -S "$QMP_SOCKET" ]; then
        echo "  Crashdump: QMP socket unavailable for $reason"
        return 0
      fi
      rm -f "$CRASHDUMP_FILE"
      echo "  Crashdump: dumping guest memory for $reason to $CRASHDUMP_FILE"
      {
        printf '{"execute":"qmp_capabilities"}\n'
        printf '{"execute":"dump-guest-memory","arguments":{"paging":true,"protocol":"file:%s"}}\n' "$CRASHDUMP_FILE"
      } | timeout 600 "$SOCAT_BIN" - UNIX-CONNECT:"$QMP_SOCKET" > "$RUN_DIR/qmp-dump-$reason.log" 2>&1 || true
      if [ -s "$CRASHDUMP_FILE" ]; then
        CRASHDUMP_CREATED=1
        echo "  Crashdump: complete ($(wc -c < "$CRASHDUMP_FILE" 2>/dev/null || echo 0) bytes)"
      else
        echo "  Crashdump: no vmcore produced; see $RUN_DIR/qmp-dump-$reason.log"
      fi
    }

    analyze_guest_crashdump() {
      [ "$CRASHDUMP_CREATED" -eq 1 ] || return 0
      if [ ! -f "$KERNEL_VMLINUX" ]; then
        echo "  crash: vmlinux unavailable at $KERNEL_VMLINUX"
        return 0
      fi
      if [ ! -x "$CRASH_BIN" ]; then
        echo "  crash: binary unavailable at $CRASH_BIN"
        return 0
      fi
      cat > "$CRASH_CMDS" << CRASHCMDS
set scroll off
sys
log
bt
ps
foreach bt
kmem -i
mount
files
quit
CRASHCMDS
      echo "  crash: analyzing vmcore with $CRASH_BIN"
      timeout 300 "$CRASH_BIN" -i "$CRASH_CMDS" "$KERNEL_VMLINUX" "$CRASHDUMP_FILE" > "$CRASH_ANALYSIS" 2>&1 || true
      if [ -s "$CRASH_ANALYSIS" ]; then
        echo "  crash: analysis written to $CRASH_ANALYSIS"
      else
        echo "  crash: analysis produced no output"
      fi
    }

    echo "  Booting QEMU VM..."
    QEMU_ACCEL=""; if [ "$HAS_KVM" -eq 1 ]; then QEMU_ACCEL="-accel kvm -cpu host"; echo "  (KVM mode)"; else QEMU_ACCEL="-accel tcg"; echo "  (TCG mode)"; fi
    echo "  Kernel append: $KERNEL_APPEND"
    "$QEMU_BIN" \
      -kernel "$KERNEL_IMG" \
      -initrd "$RUN_DIR/initrd.img" \
      -append "$KERNEL_APPEND" \
      $QEMU_ACCEL \
      -m "''${QEMU_MEMORY_MB}M" \
      -smp 1 \
      -nographic \
      -qmp "unix:$QMP_SOCKET,server,nowait" \
      -drive "file=$STORE_IMG,format=raw,if=virtio,cache=unsafe" \
      -no-reboot \
      < /dev/null \
      > "$VAL_LOG" 2>&1 &
    QEMU_PID=$!

    QEMU_RC=0
    QEMU_TIMED_OUT=0
    DUMPED_FOR_PANIC=0
    # Adding a valid large timeout to the epoch time can overflow Bash.
    QEMU_STARTED_AT=$(date +%s)
    while kill -0 "$QEMU_PID" 2>/dev/null; do
      if [ "$CRASHDUMP_MODE" = "1" ] && [ "$DUMPED_FOR_PANIC" -eq 0 ] \
         && grep -aE 'Kernel panic|Oops:|BUG:|WARNING:' "$VAL_LOG" >/dev/null 2>&1; then
        DUMPED_FOR_PANIC=1
        capture_guest_crashdump "panic"
        analyze_guest_crashdump
      fi
      now=$(date +%s)
      if [ "$((now - QEMU_STARTED_AT))" -ge "$TIMEOUT_SEC" ]; then
        echo "  QEMU timeout after ''${TIMEOUT_SEC}s"
        QEMU_TIMED_OUT=1
        capture_guest_crashdump "timeout"
        analyze_guest_crashdump
        kill -TERM "$QEMU_PID" 2>/dev/null || true
        sleep 5
        kill -KILL "$QEMU_PID" 2>/dev/null || true
        break
      fi
      sleep 2
    done
    if wait "$QEMU_PID" 2>/dev/null; then
      QEMU_RC=0
    else
      QEMU_RC=$?
    fi
    echo "  QEMU exit code: $QEMU_RC"
    if [ "$CRASHDUMP_MODE" = "1" ] && [ "$CRASHDUMP_CREATED" -eq 0 ] \
       && grep -aE 'Kernel panic|Oops:|BUG:|WARNING:' "$VAL_LOG" >/dev/null 2>&1; then
      capture_guest_crashdump "post-exit"
      analyze_guest_crashdump
    fi
    rm -f "$QMP_SOCKET"

    echo "  QEMU boot completed"
    BOOT_LINES=$(wc -l < "$VAL_LOG" 2>/dev/null || echo 0)
    echo "  Boot log: $BOOT_LINES lines"

    # ── Parse validation rows from boot log ──────────────────────────────

    echo ""
    echo "=== FUSE xfstests Validation Results ==="

    PASSC=0
    FAILC=0
    BLOCKC=0
    SKIPC=0
    UNSUPC=0

    # Reduce marked records once per snapshot. Counts and JSON consume the
    # same exact-key verdict even if later cleanup also reports a failure.
    ROWS="$RUN_DIR/guest-rows.tsv"
    validation_rows() {
      # Treat serial output as bytes. A diagnostic may end mid-character.
      LC_ALL=C ${pkgs.gawk}/bin/awk -f ${../../scripts/xfstests-guest-rows.awk} "$VAL_LOG" | LC_ALL=C sort > "$ROWS"
    }
    validation_rows
    if [ ! -s "$ROWS" ]; then
      printf '\nTIDEFS-ROW BLOCKED: harness_no_validation_rows -- no validation rows parsed from QEMU boot log\n' >> "$VAL_LOG"
    fi
    ALL_OPS=$(cut -f1 "$ROWS")

    if [ "$QEMU_TIMED_OUT" -eq 1 ]; then
      # An earlier row result does not establish that the VM completed.
      printf '\nTIDEFS-ROW BLOCKED: qemu_timeout -- QEMU did not complete within %ss\n' "$TIMEOUT_SEC" >> "$VAL_LOG"
      # Allow the guest's serial CRLF, but not a start banner quoted inside
      # a diagnostic or a row outside this run's request.
      ACTIVE_XFSTEST=$(
        LC_ALL=C ${pkgs.gawk}/bin/awk -v tests="$TEST_LIST" '
          BEGIN {
            count = split(tests, names, " ")
            for (i = 1; i <= count; i++) requested[names[i]] = 1
          }
          /^=== Running / {
            sub(/\r$/, "")
            if ($3 in requested && $0 == "=== Running " $3 " ===") active = $3
          }
          END { if (active != "") print active }
        ' "$VAL_LOG"
      )
      if [ -n "$ACTIVE_XFSTEST" ]; then
        active_op="xfstests_$ACTIVE_XFSTEST"
        if ! printf '%s\n' "$ALL_OPS" | grep -Fx "$active_op" >/dev/null 2>&1; then
          printf '\nTIDEFS-ROW FAIL: %s -- QEMU timeout after %ss while row was active\n' "$active_op" "$TIMEOUT_SEC" >> "$VAL_LOG"
          ALL_OPS=$(printf '%s\n%s' "$ALL_OPS" "$active_op")
        fi
      fi
    elif [ "$QEMU_RC" -ne 0 ]; then
      printf '\nTIDEFS-ROW BLOCKED: qemu_exit -- QEMU exited with status %s\n' "$QEMU_RC" >> "$VAL_LOG"
    elif ! LC_ALL=C grep -aFqx -e 'TIDEFS_FUSE_XFSTESTS_DONE' -e $'TIDEFS_FUSE_XFSTESTS_DONE\r' "$VAL_LOG"; then
      printf '\nTIDEFS-ROW BLOCKED: guest_completion -- guest did not emit the completion marker\n' >> "$VAL_LOG"
    fi

    for requested in $TEST_LIST; do
      requested_op="xfstests_$requested"
      if ! printf '%s\n' "$ALL_OPS" | grep -Fx "$requested_op" >/dev/null 2>&1; then
        printf '\nTIDEFS-ROW BLOCKED: %s -- requested test produced no parsed validation row\n' "$requested_op" >> "$VAL_LOG"
      fi
    done
    validation_rows
    while LC_ALL=C IFS=$'\t' read -r op status detail; do
      echo "  $status: $op $detail"
      case "$status" in
        pass) PASSC=$((PASSC + 1)) ;;
        fail) FAILC=$((FAILC + 1)) ;;
        blocked) BLOCKC=$((BLOCKC + 1)) ;;
        skip) SKIPC=$((SKIPC + 1)) ;;
        unsupported) UNSUPC=$((UNSUPC + 1)) ;;
        *) echo "invalid guest status: $status" >&2; exit 1 ;;
      esac
    done < "$ROWS"

    echo ""
    echo "Validation matrix: $PASSC passed, $FAILC failed, $BLOCKC blocked, $UNSUPC unsupported, $SKIPC skipped"
    echo "Validation log: $VAL_LOG"
    echo ""

    # ── Produce JSON validation report ───────────────────────────────────

    COMMIT="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
    RUN_ID="fuse-xfstests-$(date -u +%Y%m%dT%H%M%SZ)"
    KERNEL_VER="$(grep 'kernel_version=' "$VAL_LOG" 2>/dev/null | head -1 | cut -d= -f2 | tr -d '\r' || echo unknown)"
    TIMESTAMP="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
    ACCEL_MODE="tcg"; if [ "$HAS_KVM" -eq 1 ]; then ACCEL_MODE="kvm"; fi

    json_string() {
      ${pkgs.python3}/bin/python3 -c 'import json, sys; print(json.dumps(sys.argv[1]))' "$1"
    }

    JSON_COMMIT=$(json_string "$COMMIT")
    JSON_KERNEL_VER=$(json_string "$KERNEL_VER")
    JSON_KERNEL_IMG=$(json_string "$(basename "$KERNEL_IMG")")
    JSON_KERNEL_VMLINUX=$(json_string "$KERNEL_VMLINUX")

    JSON_FILE="$RUN_DIR/validation.json"
    cat > "$JSON_FILE" << JSONEOF
{
  "run_id": "$RUN_ID",
  "commit": $JSON_COMMIT,
  "timestamp": "$TIMESTAMP",
  "kernel_version": $JSON_KERNEL_VER,
  "qemu_binary": "qemu-system-x86_64",
  "kernel_image": $JSON_KERNEL_IMG,
  "kernel_vmlinux": $JSON_KERNEL_VMLINUX,
  "panic_on_warn": "$PANIC_ON_WARN_MODE",
  "crashdump": "$CRASHDUMP_MODE",
  "backend": "file",
  "validation_tier": "mounted-userspace",
  "accel_mode": "$ACCEL_MODE",
  "qemu_memory_mb": $QEMU_MEMORY_MB,
  "store_image_mb": $STORE_IMAGE_MB,
  "summary": {
    "passed": $PASSC,
    "failed": $FAILC,
    "blocked": $BLOCKC,
    "unsupported": $UNSUPC,
    "skipped": $SKIPC
  },
  "rows":
JSONEOF

    # Replace undecodable diagnostic bytes in JSON, not in the boot log.
    ${pkgs.python3}/bin/python3 - "$ROWS" >> "$JSON_FILE" <<'PYROWS'
import json
import sys

rows = []
with open(sys.argv[1], encoding="utf-8", errors="replace") as source:
    for line in source:
        name, status, detail = line.rstrip("\n").split("\t", 2)
        rows.append({
            "test_name": name,
            "group": "fuse-xfstests",
            "op": "TestRun",
            "tier": "MountedUserspace",
            "outcome": {status: detail},
            "exit_code": None,
        })
json.dump(rows, sys.stdout, indent=2)
PYROWS
    printf '\n}\n' >> "$JSON_FILE"

    echo "Validation JSON: $JSON_FILE"

    publication_failed() {
      printf 'ERROR: %s\n' "$1" >&2
      # An incomplete report blocks success but must not hide a failed row.
      if [ "$FAILC" -gt 0 ]; then exit 1; fi
      exit 2
    }

    copy_report_sidecar() {
      # Treat the destination as a file, even if a directory appeared there
      # after launch. Do not copy inside it or advertise it in the manifest.
      ${pkgs.coreutils}/bin/cp -T -- "$1" "$2" || publication_failed "$3: $2"
    }

    if [ -n "$JSON_OUT" ]; then
      OUT_DIR="$(dirname -- "$JSON_OUT")" || publication_failed "could not resolve validation output directory: $JSON_OUT"
      JSON_ARTIFACT=$(json_string "$JSON_OUT") &&
      JSON_LOG=$(json_string "$OUT_DIR/qemu-boot.log") &&
      JSON_SCOPE=$(json_string "FUSE userspace xfstests $TEST_SCOPE smoke tranche") &&
      JSON_SUMMARY=$(json_string "FUSE userspace xfstests $TEST_SCOPE smoke validation from a pinned stable Linux QEMU guest launched outside the Nix build sandbox.") &&
      JSON_COVERAGE=$(json_string "upstream xfstests $TEST_SCOPE requested rows") ||
        publication_failed "could not encode validation manifest fields"
      # Supply the effective deadline explicitly so auto-expansion happens
      # only on the original launch. Quote the full command as shell words.
      report_command=(env
        "TIDEFS_FUSE_XFSTESTS_TMPDIR=$TMPDIR"
        "TIDEFS_FUSE_XFSTESTS_PER_TEST_TIMEOUT=$PER_TEST_TIMEOUT_SEC"
        "TIDEFS_FUSE_XFSTESTS_GENERIC_013_TIMEOUT=$GENERIC_013_TIMEOUT_SEC"
        "TIDEFS_FUSE_XFSTESTS_QEMU_MEMORY_MB=$QEMU_MEMORY_MB"
        "TIDEFS_FUSE_XFSTESTS_STORE_IMAGE_MB=$STORE_IMAGE_MB"
        "TIDEFS_FUSE_XFSTESTS_PANIC_ON_WARN=$PANIC_ON_WARN_MODE"
        "TIDEFS_FUSE_XFSTESTS_CRASHDUMP=$CRASHDUMP_MODE"
        "TIDEFS_FUSE_XFSTESTS_CRASH_BIN=$CRASH_BIN"
        "TIDEFS_FUSE_XFSTESTS_KERNEL_IMG=$KERNEL_IMG"
        "TIDEFS_FUSE_XFSTESTS_KERNEL_VMLINUX=$KERNEL_VMLINUX"
        "TIDEFS_FUSE_XFSTESTS_MODULE_DIR=$MODULE_DIR"
        nix run .#fuse-xfstests-validation -- --timeout "$TIMEOUT_SEC"
        --tests "$TEST_LIST" --output "$JSON_OUT")
      if [ "$TRACE_XFSTESTS" -eq 1 ]; then report_command+=(--trace-xfstests); fi
      if [ "$KEEP_TMP" -eq 1 ]; then report_command+=(--keep-tmp); fi
      JSON_COMMAND=$(${pkgs.python3}/bin/python3 -c \
        'import json, shlex, sys; print(json.dumps(shlex.join(sys.argv[1:])))' "''${report_command[@]}") ||
        publication_failed "could not encode validation rerun command"
      mkdir -p -- "$OUT_DIR" || publication_failed "could not create validation output directory: $OUT_DIR"
      # Keep the primary report's exact-file copy behavior.
      if ! ${pkgs.python3}/bin/python3 - "$JSON_FILE" "$JSON_OUT" <<'PYOUTPUT'
from shutil import copyfile
import sys

try:
    copyfile(sys.argv[1], sys.argv[2])
except OSError as error:
    sys.exit(str(error))
PYOUTPUT
      then
        publication_failed "could not write primary validation JSON: $JSON_OUT"
      fi
      copy_report_sidecar "$VAL_LOG" "$OUT_DIR/qemu-boot.log" "could not write validation boot log"
      if [ "$CRASHDUMP_MODE" = "1" ]; then
        for artifact in "$CRASHDUMP_FILE" "$CRASH_ANALYSIS" "$CRASH_CMDS" "$RUN_DIR"/qmp-dump-*.log; do
          [ -f "$artifact" ] || continue
          copy_report_sidecar "$artifact" "$OUT_DIR/$(basename -- "$artifact")" "could not write validation crash artifact"
        done
      fi
      MANIFEST_VERDICT="go"
      MANIFEST_RESULT="passed"
      if [ "$FAILC" -gt 0 ]; then
        MANIFEST_VERDICT="no-go"
        MANIFEST_RESULT="failed"
      elif [ "$BLOCKC" -gt 0 ]; then
        MANIFEST_VERDICT="blocked"
        MANIFEST_RESULT="blocked"
      else
        MANIFEST_VERDICT="go"
        MANIFEST_RESULT="passed"
      fi
      if ! cat > "$OUT_DIR/SUMMARY.md" << SUMMARYEOF
# TideFS FUSE xfstests Smoke Validation

Generated: $TIMESTAMP

## Result

\`fuseXfstestsValidation\` ran the requested FUSE userspace xfstests tranche in
a pinned stable Linux QEMU guest launched outside the Nix build sandbox.

- Commit: \`$COMMIT\`
- Kernel: \`$KERNEL_VER\`
- Acceleration: \`$ACCEL_MODE\`
- Guest memory: \`$QEMU_MEMORY_MB MiB\`
- Guest /store image: \`$STORE_IMAGE_MB MiB\`
- Panic-on-warning mode: \`$PANIC_ON_WARN_MODE\`
- Crashdump mode: \`$CRASHDUMP_MODE\`
- Requested tests: \`$TEST_LIST\`
- Passed rows: $PASSC
- Failed rows: $FAILC
- Blocked rows: $BLOCKC
- Unsupported rows: $UNSUPC
- Skipped rows: $SKIPC

Validation outputs:

- \`$(basename "$JSON_OUT")\`
- \`qemu-boot.log\`
- \`validation-manifest.json\`

Crash/debug outputs are copied when present: \`qemu-guest-memory.elf\`,
\`crash-analysis.txt\`, \`crash.cmds\`, and \`qmp-dump-*.log\`.

## Release Meaning

This is bounded MountedUserspace Tier 3 validation for the FUSE
$TEST_SCOPE xfstests smoke tranche. It does not claim exhaustive
xfstests, fsx, fsstress, mmap, or kernel VFS coverage.
SUMMARYEOF
      then
        publication_failed "could not write validation summary: $OUT_DIR/SUMMARY.md"
      fi
      if ! cat > "$OUT_DIR/validation-manifest.json" << MANIFESTEOF
{
  "schema": "tidefs.validation.validation_manifest.v1",
  "worker_slot": "foreground-codex",
  "summary": $JSON_SUMMARY,
  "generated_at": "$TIMESTAMP",
  "source_anchor": $JSON_COMMIT,
  "verdict": "$MANIFEST_VERDICT",
  "scope": $JSON_SCOPE,
  "primary_artifact": $JSON_ARTIFACT,
  "log": $JSON_LOG,
  "qemu_memory_mb": $QEMU_MEMORY_MB,
  "store_image_mb": $STORE_IMAGE_MB,
  "validation": [
    {
      "command": $JSON_COMMAND,
      "result": "$MANIFEST_RESULT",
      "log": $JSON_LOG
    }
  ],
  "counters": {
    "passed": $PASSC,
    "failed": $FAILC,
    "blocked": $BLOCKC,
    "unsupported": $UNSUPC,
    "skipped": $SKIPC,
    "total": $((PASSC + FAILC + BLOCKC + UNSUPC + SKIPC))
  },
  "acceptance_coverage": [
    "QEMU launched outside the Nix build sandbox",
    "the pinned stable Linux guest boot",
    "FUSE device availability inside guest",
    "TideFS userspace FUSE mount",
    "basic mkdir/write/read/unlink sanity",
    $JSON_COVERAGE,
    "unmount and exact mount-owner stop rows recorded"
  ],
  "limitations": [
    "Bounded xfstests smoke tranche, not exhaustive upstream xfstests coverage.",
    "Does not replace separate fsx, fsstress, mmap, or kernel VFS campaigns."
  ],
  "residual_risk": [
    "Later FUSE tranches cover broader operation families and stress surfaces."
  ]
}
MANIFESTEOF
      then
        publication_failed "could not write validation manifest: $OUT_DIR/validation-manifest.json"
      fi
      echo "Validation copied to: $JSON_OUT"
      echo "Validation log copied to: $OUT_DIR/qemu-boot.log"
    fi

    # ── Final verdict ──────────────────────────────────────────────────

    if [ "$FAILC" -gt 0 ]; then
      echo ""
      echo "VALIDATION: FAIL -- $FAILC validation rows failed"
      echo "  Failed rows indicate bugs in the FUSE xfstests path."
      echo "  See $VAL_LOG for details."
      exit 1
    fi

    if [ "$BLOCKC" -gt 0 ]; then
      echo ""
      echo "VALIDATION: BLOCKED -- $BLOCKC blocked"
      if [ "$FAILC" -gt 0 ]; then
        echo "  Also: $FAILC failed"
      fi
      if [ "$UNSUPC" -gt 0 ] || [ "$SKIPC" -gt 0 ]; then
        echo "  Classified: $UNSUPC unsupported, $SKIPC skipped"
      fi
      echo "  Blocked rows prevented validation completion."
      echo "  See $VAL_LOG for details."
      exit 2
    fi

    echo ""
    echo "VALIDATION: PASS -- $PASSC validation rows passed"
    echo "  FUSE xfstests validation complete."
    if [ "$UNSUPC" -gt 0 ] || [ "$SKIPC" -gt 0 ]; then
      echo "  Classified: $UNSUPC unsupported (product capability limits), $SKIPC skipped"
    fi
    exit 0

  '';
in
fuseXfstestsValidationScript
