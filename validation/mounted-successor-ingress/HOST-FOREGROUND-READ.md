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

## Hold one service while the other completes across Pools

Two writable Pool processes used the same pair of Linux host services,
one worker per service. The fixture held Pool A's READ before copying
from its exact member, or held its dirty-close WRITE at the member
`fdatasync()`. It then posted the opposite operation on Pool B and waited
for that worker to reach its own gate. Releasing only B let its exact read
or its close, file sync, and directory sync finish while A remained held.
Each direction passed three times. After releasing A and killing both
owners, every read-only reopen verified the exact files (12 Pool reopens).

The READ route covers one aligned 128 KiB direct read of selected data.
The WRITE route covers the dirty close of a 4 KiB positioned write.
`pwrite()` itself still uses native admission. Pool owners retain the
FUSE replies and root selection. The fixture primes each Pool's receipt
reservation before starting the services. The tests show separation of
these two worker paths across Pool processes. They do not measure
saturation in one lane, fairness, demand activation, ordinary buffered
request routing, failure while a worker is held, or production performance.
The two file members use the same backing filesystem.

The diagnostic READ hook matches the loaned member's device and inode
before pausing the worker. The WRITE hook gates the exact member sync.
Run `dual-foreground-witness.py BIN_DIR SCRATCH write|read` from the
experimental branch in a disposable Linux guest with a fresh private
`/run`. The directory must contain the pinned CLI and both worker binaries.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Historical READ and dirty-close WRITE carrier | `e7de0f789692da7c55aee7e91f5614876e1f38c7` |
| Diagnostic and mounted fixture | `bb8e735ce848cd32987489e0a53fd01b9a7a7641` |
| Final six mounted runs | `1111c6e605a02f801a77651cf0baf3e7f923b16aa256597781d0d19b1e6f86d6` |
| Binary and fixture manifest | `20b805c2783a27de858b0f799be90f0a5803e0eccbac0f3a3d86eb88783967ef` |
| Linux | `7.0.0-44-generic` |

## Route a positioned FUSE WRITE before dirty admission

An opt-in Linux root mount sent the actual FUSE WRITE request to a shared
service before entering the ordinary dirty-write path. The receiver kept
the original reply and a copy of the exact request bytes. The worker
returned those bytes and the request tag after dropping its copy of the
slot descriptor. The receiver checked the result and the handle before
calling ordinary write dispatch. The service had no member descriptor
and performed no storage write. Close, sync, and publication stayed with
the Pool owner.

Two writable Pool processes shared one endpoint. Each mount locked one of
two fixed slots before accepting a body. The configured route refused
request shapes outside the test contract instead of falling back to an
inline write. It covered a buffered 4 KiB positioned write on a regular
file. It did not cover append, synchronous or direct writes, mmap
writeback, more than one outstanding write per mount, or shared READ on
this build.

| Arm | Observed while Pool A's worker held its request |
| --- | --- |
| One worker | Pool B did not finish its write until A was released. |
| Two workers | Pool B completed its write and file `fsync()` while A stayed held. |
| Worker loss | A's pending write and its retry returned `EIO`. The mount kept the slot locked and the file unchanged. B had already synced. |
| Owner loss | A's pending write failed. The worker kept A's slot locked after owner death and released it after retiring the held request. B had already synced. |

Each arm passed three times. In all 12 trials, a read on A returned the
previous bytes while the write was held, and a write on a different file
on A received `EAGAIN` instead of taking another slot. After the process
cuts, all 24 Pool reopens verified the expected file contents. A first
fixture tried to probe overflow on the same inode and did not reach the
adapter before the held write finished; that attempt is not evidence of
an ingress refusal.

The fixture checks the request route and selected lifetime boundaries.
It does not establish a performance gain. The worker currently validates
the packet and returns the bytes for exact owner comparison. The dirty
write and storage waits still execute on the receiver once the result
comes back. These fixed root-only fixture slots do not qualify production
identity or admission, same-mount write concurrency, cancellation races,
recovery after power loss, or a matched OpenZFS result.

Run `write-ingress.py BIN_DIR SCRATCH one|two|worker-loss|owner-loss`
from the experimental branch in a disposable Linux guest with a fresh
private `/run`. The directory must contain the pinned CLI and WRITE
service binaries. The Rocq model checks single-slot custody, exact live
completion, and refusal to reuse a slot after an unverified result. It
assumes the carrier establishes when the provider is done.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime and model | `5bb104b468f8f92363baa22eed27c051d639d6c2` |
| Mounted fixture | `526cbce2d847bc31c368e9b11af10cdc20c0beeb` |
| Final 12 mounted runs | `8c8d9205d981b7588180aaa391734896722849d8717e592bc6fea92e8f2a764a` |
| Binary and fixture manifest | `027002d53f587300da2e77cb2323fc30b330eb7d15246f1a105d9b85bab09149` |
| Rocq compile and kernel check | `ae0379f8bce0afc33ed6e08a0da8156cffdb082a72f0a790efb2b455e4811026` |
| Linux | `7.0.0-44-generic` |

## Reply to an interrupted WRITE without releasing its slot

The Linux FUSE receiver replied `EINTR` to the exact pending `pwrite()`
while the worker still held its request. A disjoint write on the same
mount got `EAGAIN` until the terminal result arrived. After a successful
drain, a fresh write to that disjoint file completed and synced. The
canceled bytes never entered dirty admission. If the worker died after
the interrupt, later writes got `EIO` and the owner kept the slot locked.
In both cases the other Pool had already completed its own write and sync.

The fixture calls libc `pwrite()` to avoid the language runtime restarting
it after the signal. It tests interruption before dirty admission. It does
not cover an interrupt racing with publication or arriving after a write
has taken effect. The Rocq model checks that an exact interrupt retains
the charge, a different tag does not change the request, and only exact
terminal completion can free a canceled slot without dispatching it.

Run the same `write-ingress.py` fixture from the branch below with
`interrupt` or `interrupt-loss`. Three runs of each arm passed. The same
build also passed three runs of each of the four original arms, for 18
mounted runs and 36 byte-exact Pool reopens. The prototype still returns
an exact packet without taking storage work off the receiver.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Experimental runtime and model | `c4ceec6d378bf6e0ce37ff0e2365ccec457d255c` |
| Mounted fixture | `1f38b8f0211fa72a82312e1ee28de6deb683aa20` |
| Final mounted runs | `e41776456fabd21fcbd046c47b0ef22b4bac285dda401afd90388ed1ffdc4a0d` |
| Binary and fixture manifest | `4bdf14eefadbf415302b16a8f8d8af373130f16278b4f6a4bc5221dd6d3c9945` |
| Rocq compile and kernel check | `bb3ae8c8679ba73da55a3164d1bb86f68349cc2069076ac21363fd1eeb56806e` |
| Linux | `7.0.0-44-generic` |

## Rejoin a hosted read after its open view changes

The shared READ worker held an admitted 128 KiB direct FUSE read before
payload I/O. An overwrite or truncate synced on the same mount before
that worker resumed. The earlier prototype returned `EAGAIN` after the
write withdrew its open view. The new completion path waits for verified
worker bytes, checks the live handle, releases the raw lease, and rechecks
the binding under the Pool owner. If the view changed, the owner reads the
same range from the live inode. It does not retry failed worker I/O.

| Disposable Linux case | Application result |
| --- | --- |
| Overlap with a synced overwrite | The original read returned the exact replacement bytes. |
| Overlap with a synced truncate | The original read returned the exact 64 KiB prefix. |
| Interrupt | The interrupted read returned `EINTR`; a new read on the same handle returned exact bytes. |
| READ worker loss | The held read returned `EIO` and the Pool owner stayed live. |
| Reply deadline | The held read returned `EIO`; after worker release the same owner admitted another hosted read. |

All five cases recovered exact live file contents after killing the
Pool owner and reopening read-only. In a separate pair with two Pool
owners, Pool B's read waited for Pool A at READ width one and completed
before A's release at width two. With WRITE width held at two, the
second owner synced while the first owner's hosted append was held.
Pool A's hosted guard read also finished before that write was released.
Both Pools reopened with the expected payload and guard bytes.

The tested read route uses a clean aligned direct handle. The WRITE
hold covers a physical append during `fsync()`, not general `pwrite()`
routing. The experiment still prepares reads and verifies the returned
bytes on the owner side. A withdrawn view can also make the dispatcher
perform a live read. Keep the candidate off `master` until the current
storage authority can support this completion without a blocking live
read on the dispatcher. Test reuse under pressure and qualify equal-cost
ordinary traffic on the same runtime before expanding the route.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private base, implementation and fixture | `5e0b3aa4cff6bf9ea456915093e8913e8f118396`, `8d0cb9be9c66080affeeb49c2282ee2f0437ec28`, `70643c890727333aed74620d3478461c65b65aab` |
| CLI, READ and WRITE probes | `dcae0685f4887e9cb7b1dea0113daa230caed9b98260e18dcb88092576cd427d`, `dc6577a0a90fad7747c5ad687fbb56a441f0cb9364792f5d77182e077abdd36f`, `e3cdda88fa6019e5e2b6d5df448167a3725610709ee21d429187f623f05a4a51` |
| Five mounted read and recovery cases | `0344e5021a1f95ad400d8a6820e210163ecf872af639041fe41a5c42f274f941` |
| One and two shared READ workers | `7fefd44d6ec4ae5b5d649c37dbbc7533b229116ba40104880e0527bc9520a977`, `494ddf79e0f308680546a7714ae42cf857ab5b0ae4ae1de37cdde6125f90da88` |
| Rocq reply selection model | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

## Repost a withdrawn read once before its original deadline

A qualifying read can use the shared READ service again instead of
reading the live payload on the dispatcher. The trial retires the first
transfer and drops its lease before looking up the live view. It tries
the Pool owner without waiting and can post one fresh clean range into
the same reply slot. It keeps the original request deadline and checks
the handle and view again before returning bytes. Manifest and receipt
planning still run on the dispatcher.

| Mounted case | Result |
| --- | --- |
| One synced overwrite | The same request reached a different member offset on the shared worker and returned the exact replacement. |
| Two synced overwrites | The second overwrite withdrew the reposted view. The request returned `EAGAIN` without a third transfer. |
| Reposted worker held past the deadline | The request returned `EIO` on the original deadline. Worker release still drained custody. |
| Synced truncate to 64 KiB | The shortened file did not qualify for retained clean-read admission. The request returned `EAGAIN` without an inline payload read. |

Two diagnostic runs of each row passed. Interrupt, worker loss, and
first-attempt deadline controls also passed. All eleven cases reopened
with exact file contents after Pool owner loss. An earlier uninstrumented
overwrite finished once but another run did not reach the second worker
rendezvous. The fixture did not capture the refusal reason in that run.
The diagnostic results do not establish reliable admission or better
performance. Keep the prototype private. A production path needs to
handle short and dirty views without blocking the dispatcher or exposing
ordinary reads to internal retry conditions.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime and fixture | `eabc74bfa79914964ed7f52eb61f85e83221108f`, `1d3f4445e99dd0ba6c3a26d4ea8b78e5ec4d6728` |
| Linux CLI and READ worker | `1f69f2d2c3bb439188e8b42eb0032ac54ecd8d9d6608026dde8f13a00481829c`, `88d1fe33bb99ccb53ce3b87e92aa73eba7fe82f0975ca4739cd5db1f10780766` |
| Eleven diagnostic mounted cases | `7e8a714982015ee3ee0850df33afbb179a8e3c03ffdd68d426e95bcebffc23e1` |
| Earlier uninstrumented refusal | `892c4a5dd52a2ac724e07c90e9d8639ac63edbed5a363feaff159532ebc0b238` |
| Rocq repost and deadline model | `e70ed2b02bbb05140ba7ad843b0286e87e58d01206b3dd29392066a9b0b9e012` |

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
