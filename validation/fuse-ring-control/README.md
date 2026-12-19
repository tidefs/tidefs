# Compare classic and ring FUSE delivery

In this control, a small libfuse daemon serves immutable bytes from
memory. Switching only its transport lowered the 4 KiB read tail but
added nine threads on a nine-vCPU guest. The experiment does not run
TideFS or measure storage throughput.

## Run on a disposable Linux guest

Use a FUSE kernel with `CONFIG_FUSE_IO_URING` and a private build of
libfuse 3.18.2 at `libfuse/libfuse@0338447480`. Build it with liburing
and libnuma development headers. The measured build used liburing 2.5
and libnuma 2.0.18. With `LIBFUSE` set to the absolute source directory
and `BUILD` to its absolute Meson build directory, run:

```sh
meson setup "$BUILD" "$LIBFUSE" --buildtype=release \
    -Denable-io-uring=true -Dutils=false -Dtests=false \
    -Dexamples=false -Duseroot=false
grep -Fx '#define HAVE_URING' "$BUILD/fuse_config.h"
ninja -C "$BUILD"
cc -std=c11 -O2 -Wall -Wextra -Werror -D_FILE_OFFSET_BITS=64 \
    -I"$LIBFUSE/include" -I"$BUILD" validation/fuse-ring-control/ring-control.c \
    -L"$BUILD/lib" -Wl,-rpath,"$BUILD/lib" -lfuse3 -pthread -o ring-control
```

Run the control as root on the disposable guest. The module parameter
affects the entire guest, not just the test mount. Use a guest with no
other FUSE mounts and restore the parameter when the run ends:

```sh
(
    set -eu
    param=/sys/module/fuse/parameters/enable_uring
    original=$(cat "$param")
    scratch=$(mktemp -d /dev/shm/tfs-fuse-ring.XXXXXXXX)
    trap 'printf "%s\n" "$original" >"$param"; rmdir "$scratch"' EXIT
    trap 'exit 130' INT HUP TERM
    printf 'Y\n' >"$param"
    unset FUSE_URING FUSE_URING_QUEUE_DEPTH
    for order in first repeat; do
        set -- --count 512 --pairs 4
        if [ "$order" = repeat ]; then set -- "$@" --reverse; fi
        timeout -k 6 55 unshare --mount --propagation private --net \
            python3 -B validation/fuse-ring-control/check.py \
            ./ring-control "$scratch" "$@" >"$order.jsonl"
    done
)
```

## Interpret the control

Both arms mount the same daemon read-only and use buffered reads with
page-discard advice. The client checks every byte. The daemon counts
each request by its actual transport, so kernel page hits and silent
fallback cannot pass the test. The ring arm uses queue depth two. Each
arm must release the open handle, unmount, and exit without a reply
error.

Two opposite-order runs on Linux `7.0.0-44-generic` verified 16,384
reads and 16 releases, all on the requested transport. The table shows
medians of four per-arm percentiles per run. Guest CPU steal across the
measured reads was 0.00% and 0.12%. The setup pilot is excluded.

| Transport | 4 KiB p50 / p95, first (µs) | 4 KiB p50 / p95, repeat (µs) | 128 KiB p50 / p95, first (µs) | 128 KiB p50 / p95, repeat (µs) |
| --- | ---: | ---: | ---: | ---: |
| Classic | 73.3 / 89.0 | 73.1 / 95.3 | 136.2 / 160.2 | 134.3 / 159.1 |
| Ring | 30.7 / 57.5 | 30.3 / 56.2 | 110.9 / 153.2 | 106.8 / 149.0 |

Classic used one daemon thread and 2,428–2,436 KiB of process RSS at
the post-read sample. The ring used ten threads and 2,932–3,208 KiB.
Daemon peak virtual size grew from 12,516 to 104,856 KiB; that is not
resident memory. These figures do not include kernel ring charges.
The comparison also does not exercise concurrent callers, interrupts,
or unmount with in-flight requests. Keep the TideFS transport unchanged
until a mounted TideFS candidate covers those boundaries.

| Evidence | SHA-256 |
| --- | --- |
| First run | `88d32693a3197bb5ae2443383b0e09696d4fd4c25e67779f7bf46dcfec0cce3b` |
| Reversed order | `9ae35c77eb1c85e56511c6f2eb69c4898f2bedd1b2323932fc235799f87ca395` |

## Share one userspace ring

One userspace submission and completion ring can service all Linux FUSE
queue IDs. This control keeps two slots per kernel queue. Stock libfuse
gives each queue its own pinned thread. The shared arm gives all queues
one unpinned dispatcher and keeps the separate `/dev/fuse` receiver.
The diagnostic library supports inline callbacks only. Do not install
it or use it for production mounts.

1. Keep the stock `ring-control` executable from the previous build.
   Apply [`libfuse-shared-ring.patch`](libfuse-shared-ring.patch) to a
   second libfuse checkout at `libfuse/libfuse@0338447480`:

   ```sh
   git -C "$SHARED_LIBFUSE" apply --unidiff-zero \
       "$TIDEFS/validation/fuse-ring-control/libfuse-shared-ring.patch"
   ```

   `SHARED_LIBFUSE` is the second libfuse checkout. `TIDEFS` is the
   absolute path to this repository. The diagnostic patch retains
   libfuse's [LGPL terms](LGPL2.txt).
2. Repeat the build using the patched checkout and a separate build
   directory. Link the same `ring-control.c` against the patched
   library and name the executable `ring-control-shared`.
3. Use the same guest-only setup and cleanup above. Replace the
   `for` loop in that procedure with the following commands:

   ```sh
   for order in first repeat; do
       set -- --per-cpu 512 --rounds 3
       if [ "$order" = repeat ]; then set -- "$@" --reverse; fi
       timeout -k 6 55 unshare --mount --propagation private --net \
           python3 -B validation/fuse-ring-control/shared.py \
           ./ring-control ./ring-control-shared "$scratch" "$@" >"shared-$order.jsonl"
   done
   ```

The serial arm tests 4 KiB and 128 KiB buffered reads, one CPU at a
time. In the parallel arm, nine client processes read disjoint 4 KiB
pages and all nine reading intervals must overlap. All arms verify exact
bytes, request transport, release count, and clean unmount. Throughput
includes page advice and byte checks; latency covers `pread` only.

Linux `7.0.0-44-generic` served 331,776 exact reads and 486 releases
across the two rotated runs. The table shows medians across the three
rotations in each run, first / repeat. Guest steal was 0.18% / 0.06%.

| Transport | Serial 4 KiB p95 (µs) | Serial 128 KiB p95 (µs) | Parallel 4 KiB p95 (µs) | Parallel reads/s | Daemon threads |
| --- | ---: | ---: | ---: | ---: | ---: |
| Classic | 92.6 / 90.1 | 170.2 / 165.4 | 227.0 / 214.3 | 45,878 / 53,207 | 1 |
| Stock ring | 52.5 / 52.6 | 148.4 / 151.6 | 56.9 / 60.8 | 144,139 / 127,281 | 10 |
| Shared ring | 93.3 / 91.8 | 179.7 / 178.9 | 180.0 / 184.8 | 61,413 / 56,072 | 2 |

The shared ring used 2,636–3,732 KiB RSS after reads, versus
2,760–4,148 KiB for the stock ring. Peak virtual size dropped from
104,856 to 39,224 KiB. These process figures exclude kernel charges.
The shared dispatcher lost stock libfuse's isolated 4 KiB gain. It
improved overlapping reads relative to classic FUSE, but it does not
qualify a TideFS runtime change. The test did not cover interruption
or unmount with outstanding reads.

| Evidence | SHA-256 |
| --- | --- |
| First shared run | `8aa1e832c9c9280cd51722019ac19c4a1d770359dfe747a0d59fc1d95d402871` |
| Reversed shared run | `1c72b4ed537894bd9ee71622cacb684eeab2a3d004adc89c083b744fe212cd99` |
