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

## Follow-up gate

Make progress safe when retention and reclaim run on writable media. Record
which owner operation withdrew the open view and distinguish logical edits
from physical-only work. The next candidate must preserve exact replies
for independent stable readers without returning stale bytes or making a
client poll `EAGAIN`. A missing terminal message currently strands the raw
pin until reopen; the deadline bounds the application wait, not custody.
Retain bounded custody until retirement is proven and test late retirement,
owner loss, service loss and exact reopen together. Repeat the two-Pool
hold with writable owners. The one-worker pair proves shared routing, not
throughput scaling or a host-wide admission limit. The ordinary dirty close
still owns its synchronous media barrier. No archive or matched OpenZFS
speedup is claimed.
