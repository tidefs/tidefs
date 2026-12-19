# Retry the oldest deferred native READ

This fixture tests the experimental native FUSE carrier. It does not measure
performance or change the default mount path. Run it in an idle disposable
Linux guest with `/dev/fuse`, a private mount namespace, a private `/run` with
an empty `/run/tidefs`, and a scratch filesystem mounted with at least 1.5 GiB
free. It creates two file-backed Pools under scratch and imports their exact
member files. Do not run it in a namespace with a live Pool.

1. Stage the CLI as `trial` and the shared worker executables
   `tidefs-host-file-read` and `tidefs-host-file-write` as `reader` and
   `service` in a private directory `stage`. Use the same workers for both
   control and candidate. The control CLI is `88b4e23bd86`; the candidate
   runtime is `9bd86c521c`.
2. Build the observer with
   `cc -std=gnu11 -Wall -Wextra -Werror -fPIC -shared hold.c -o stage/hold.so -ldl`.
3. Set `TIDEFS_ROOT_AUTHENTICATION_KEY_HEX` to a fresh disposable 32-byte key
   encoded as hex. In the isolated namespace, run
   `timeout -k 15s 120s python3 -IBu run.py stage /path/to/scratch control`
   with the control binary. Run `retry` and `conflict` with the candidate.
   Check for no leftover mounts or workers after each case.

The observer holds two exact member payload reads on different provider
threads and records the real FUSE requests. The third read targets another
range of the second file. Releasing the second worker must let that read
finish without releasing the first worker in `retry`, and must not do so in
`control`. In `conflict`, an older actual `fsync()` blocks the queued read.
All cases check the peer Pool's reads, held selectors, scrub and exact cold
reopen. An OPEN can decline a clean view; the fixture retries a bounded number
of fresh OPENs before the cut and requires actual shared READ traffic before
it starts. An inline read is not evidence for the cut.
