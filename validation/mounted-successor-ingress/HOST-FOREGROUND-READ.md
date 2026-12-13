# Hosted foreground READ on ordinary Linux FUSE

The experiment sent a mounted direct read's manifest and data to one shared
Linux READ service. The Pool owner retained the reply, the exact open handle,
and the raw allocation pin. It checked the returned frames and receipts
before replying. While the hosted request was held, a separate read, write
and sync completed on the same mount. Two independent read-only Pool owners
also sent real requests to one service and got exact replies. Writable
completion can still return `EAGAIN` when the owner withdraws the open view,
even when the test application has not edited the file. Keep the candidate
out of `master`.

## Test scope

| Input | Value |
| --- | --- |
| Candidate | `experiment/ordinary-fuse-host-read` at `8b4abc6602b5f31667de18f1daba9ca1e4620df1` |
| CLI SHA-256 | `d4cbbf762ba0a989f6b620dc08e865daa900b9a76ef718486c50dc8e58c54ac5` |
| READ service SHA-256 | `e6429fef47002fd4d89aad8cba295795eb2633695d93c9d998e15f9655ec8948` |
| Guest | Linux `7.0.0-44-generic`, Rust `1.88.0`, private mount namespace |
| Pool | Fresh 512 MiB file-backed singleton per case on disposable ext4; authenticated roots, `noatime` |
| Read | One aligned 128 KiB `preadv` on an `O_RDONLY\|O_DIRECT` handle; exact file contents from a committed 512 KiB file |

The fixture stopped the service with `SIGSTOP` before posting. It waited
for the connection to appear in the listener backlog and checked the
application's Linux stack for a FUSE wait before letting the request proceed.
With the same binary and the service disabled on the mount, the exact read
finished while the listener stayed stopped and its backlog stayed empty.
The threaded service reads only the two ranges supplied by the owner at each
phase: the indexed record and its placement receipt. The owner selects the
data range after authenticating the manifest. Service loss did not invoke
an inline member-read fallback. No new on-disk format was used.

| Observation | Result |
| --- | --- |
| Resume a held request | Exact 128 KiB in successful writable controls; other writable runs returned `EAGAIN` without new writes to the target. |
| Keep the request held while issuing unrelated same-mount work | The guard read, write and file `fsync` finished. Killing the worker then returned `EIO` for the held read. |
| Write and sync another file and the directory before releasing the held request | The unrelated operations finished. The held read returned `EAGAIN` instead of bytes from the withdrawn view. |
| Leave the service stopped and send no new filesystem request | A held read returned `EIO` after 5.006 s, with the service still alive and the connection still queued. |
| Stop one service with two separate Pool owners active | The shared listener held two requests. In three fresh read-only pairs, both completed exact reads when the one-worker service resumed. In one writable pair both queued, but one returned `EAGAIN`. |

For the completed failure and deadline cases, the harness killed the owned
mount process and reopened the media read-only. It checked all names and
bytes in two passes: 528,256 bytes for the original two files and 533,504
bytes when the unrelated write was synced. Each completed read-only pair
also reopened and verified both files. This exercised process loss, not
physical power loss or clean writable export. The disposable harness drained
the mounts and left the scratch device unmounted.

## Writable revalidation

Waiting for pins before idle reclaim and the file-sync checkpoint did not
fix the mixed case. Both intermediate builds still returned `EAGAIN` after
an unrelated write and sync. The next candidate rechecked the live handle
and, after broad view withdrawal, compared the resident inode's content
version and size and the pinned member's placement identity. The check
uses the existing owner without reading from media. An uncertain Pool,
a dirty target, or a changed identity cannot authorize a reply.

| Input | Value |
| --- | --- |
| Candidate | `experiment/ordinary-fuse-host-read` at `adf0a5b36634b8cbe0e39cb367bb84cb395d6264` |
| CLI SHA-256 | `86253b1e9248a94e3d47b669e355e445b003a0ed0d860dab93eb3546f1924ba2` |
| READ service SHA-256 | `ff5667a2905c17386f64b5e9ddb2194972b49783e0738a9bd629f81a9f1a9c95` |
| Fixture SHA-256 | `d12f2b264acf2f26a4eae2f6ec7c741588064d5700a483345667628d7c6ca56c` |

Three complete runs used fresh writable Pools and kept reclaim enabled. In
all three, an unrelated read, write and file `fsync` finished while the
service was stopped, then the original read returned the exact 128 KiB.
When the other request edited the target range and synced it, the parked
read returned `EAGAIN`. The reopened file contained the exact new bytes.
In each run, two writable Pool owners queued requests to the same stopped
one-worker service and both got exact replies on resume. The service-loss
and five-second deadline cases still returned `EIO`. The completed rows
verified every file after process loss and read-only reopen.

In one earlier run the stale-case read did not enter the service: view
admission declined and the ordinary path returned bytes before the target
edit. That row does not test stale completion. It does show that the opt-in
route is not assured for otherwise matching reads on a writable import.

## Follow-up gate

Make admission reliable for qualified reads, and test busy-owner and
cold-inode decisions without blocking the dispatcher. Separate a client
reply deadline from worker custody. Retain the bounded pin until terminal
retirement can be proven, including after deadline, interrupt, and process
loss. Test the mounted failure cases and exact reopen together. The
one-worker pair proves shared routing, not throughput scaling or a
host-wide admission limit. The ordinary dirty close still owns its
synchronous media barrier. Keep the candidate off `master`; no archive or
matched OpenZFS speedup is claimed.
