# Shared ordinary writes on the current raw format

The private port sent ordinary mounted writes through a host write service
shared by distinct Pool owners. It did not improve durable-write throughput
consistently: the worker stabilized each body separately, while the owner
still ran its normal commit and final barrier. Keep the port private.

## What ran

On the qualified path, a full plain chunk into an empty file used the
current Store record encoder. The owner reserved the exact ordinary append
frontier and sent the body, its placement receipt and the stop header to
one host worker. The worker wrote, flushed and read back the bytes. The
owner installed their records only after the terminal success and live
identity checks. File `fsync` still ordered publication under that owner.
There was no change to the inventory or selector wire and no detached body
range. Other raw members and file layouts were not qualified here. The
fixture used root-owned development images; this is not a production
service or permission model.

## Mounted progress and recovery

The hold intercepted the actual member write from the shared service, not
an owner-side sleep. With one worker and Pool A held, Pool B's write
reached its own FUSE process but not its member; native reads of both
Pool guards completed. With two workers, B wrote, synced, exported and
reopened byte-exact while A was still held. Both runs refused a competing
same-Pool append without altering the member or the conflict file. Killing
A's owner during the hold did not permit import while the worker still
held the import descriptor. Reopen after worker exit recovered the exact
predecessor. These runs show cross-Pool capacity sharing, not concurrent
same-Pool append reservations or actual host read-lane routing.

The cut fixture observed all three current selector copies. A cut before
the worker's success status and a cut after `write()` returned but before
file `fsync()` both retained the exact predecessor. Altering the worker's
readback produced `EIO`, refused a subsequent mutation and withheld label
export; it also recovered the predecessor. Only the `fsync()` control
selected the successor and reopened the 64 KiB body. All read-only
reopens left the member unchanged. These were process cuts, not a
power-loss qualification. `SharedAppendFrontier.v` and
`MountedBodyAdmission.v` compiled with their stated assumptions; they
model the relevant ordering and custody, not the whole port.

## Matched measurement

The two TideFS modes used the same binary and a 512 MiB file-backed
singleton. The workload performed 16 ordinary 64 KiB writes with file
`fsync`, close and a final directory sync. The candidate matched plain
payloads rather than a marker. Each median summarizes three untraced
runs interleaved with OpenZFS 2.2.2 under the same kernel and VM. Every
run reopened read-only and compared 1 MiB twice.

| Clients | Mode | Median MiB/s | Median file p95 |
| ---: | --- | ---: | ---: |
| 1 | Native TideFS | 6.553 | 10.25 ms |
| 1 | Shared write lane | 5.731 | 12.13 ms |
| 1 | OpenZFS | 25.660 | 2.64 ms |
| 4 | Native TideFS | 10.583 | 25.69 ms |
| 4 | Shared write lane | 10.808 | 24.33 ms |
| 4 | OpenZFS | 48.150 | 6.35 ms |

In separate traces, all 16 candidate bodies reached the host worker at
either client count. Four clients also recorded 12 queued write arrivals
and 12 queued file syncs. Native timed owner syncs were 80 and 34 at one
and four clients. The hosted owner still issued 80 and 24, and the worker
added 16 `fdatasync` calls in either case. The one-client owner replaced
its roughly 67 KiB body-bearing append with a 905-byte append at each
publication, but did not remove the owner barrier. Four-client throughput
was effectively flat in this short run. OpenZFS still delivered about
4.5 times the candidate's four-client throughput.

The [owner-drain trial](HOSTED-OWNER-DRAIN.md) carried exact terminal
evidence into the normal ordered dependency drain without a separate
worker barrier per body; the implementation remains private. Any such route must still
prove that the acknowledged bytes, Pool receipt and selected filesystem
root have the required durability. Keep the native path as the same-binary
control; test actual same-mount progress and independent host read routing
separately rather than counting either as a consequence of this port.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `e67831be7f0dcabbc06e677b1a2f9def6ef4d7dd` |
| Capacity and timing fixture | `8434f459bd88d29b8a38cd8b7e66f307d79b52ef` |
| Three-selector cut fixture | `21842a6a512996375fd332f50b9d8c694c39b781` |
| Linux `tidefsctl` | `ff853c5d16efbd6a5627aacbd8acd572e95cb425cfbf0cc7e1f2a820a5a04e98` |
| Linux `tidefs-host-io` | `8adc15e5590278e5e0fd3b675aff23e292b4f6f3dc13fbc0b7c39d01c1e21a4e` |
| Retained log and trace manifest | `2e03b6f676b3f06b3a7852c68bffb12f9cb385bf6d5bbc4eaa0bbe5827edef91` |
