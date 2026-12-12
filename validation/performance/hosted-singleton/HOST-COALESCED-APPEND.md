# Hosted transfers at the ordinary coalesced append boundary

A private trial moved the coalesced data-prefix transfer of a mounted
`fsync()` to a separate host write worker. The Pool owner still held its
existing serialization boundary and waited for the worker. It kept the
original tail check, member barrier, strict readback and root publication.
The worker did not issue a second durability barrier.

The trial covered a managed Linux root on one plain development file. It
used the owner's existing contiguous append bytes, including the stop
header. The owner copied those bytes into a sealed memory file. The worker
used `splice` through a kernel pipe, without a second userspace payload
buffer. The import lock followed the member descriptor, so a dropped owner
could not make an in-flight range available for takeover. The worker had no
root selection authority. No on-disk format changed.

## Mounted results

| Case | Observed outcome |
| --- | --- |
| 128 KiB buffered write followed by `fsync()` | The host worker performed three transfers to the exact member without issuing `fsync` or `fdatasync` on it. Export and read-only reopen returned the exact payload. |
| `EIO` injected into the second worker-to-member transfer | One transfer had succeeded. The original `fsync()` and its retry returned `EIO`, and the owner withheld label export. Read-only reopen recovered the exact empty predecessor without changing the member. |

## Shared write capacity and owner loss

Two mounted Pool owners used one write service. The fixture held Pool A's
worker just before its first splice to the member. With one worker, Pool B's
`fsync()` waited. With two workers, B reached its own member and synced
before A was released. Both Pools reopened with exact payload and guard
bytes. A's already-open direct read waited in both runs. These are controls
for the next change, not evidence of same-mount progress.

In a separate two-worker run, the fixture killed A's owner after B synced
and before releasing A's worker. A's `fsync()` disconnected. Read-only
import refused takeover and left A's member unchanged. The same worker
then wrote the reserved prefix and dropped its import claim. A reopened
read-only with its empty predecessor and exact guard; B reopened with its
synced payload and exact guard.

The transport now separates submission from polling, but the caller still
waits inside the existing append boundary. That boundary installs
provisional Store index entries before the transfer. Releasing the lock
there would let readers see those entries and would not protect the
frontier against another publisher.

## Private append reservation

The new Pool API reserves one raw prefix for an immutable payload and its
placement receipt. On Linux, while the actual write worker was held, the
Pool still returned exact bytes for an unrelated object. It did not expose
the pending object or advance the raw frontier, and it refused a competing
write without fencing the owner.

After a successful transfer, the owner checked the live frontier, ran the
member barrier, and verified the recorded bytes before indexing either
record. The live Pool returned the exact payload and receipt. Read-only reopen
found the exact payload without changing the selected root. Killing the
worker fenced the owner and left the pending key absent. In a separate fault, flipping a payload byte after the
worker reported success caused readback to reject the prefix without
indexing it. That fault was tested in the live owner, not on reopen.

## Same-mount progress with a private append

The FUSE session now parks a qualified `fsync()` while the worker holds its
private prefix. In the mounted test, a direct read on that mount returned
exact guard bytes before the worker was released. A rename stayed pending
until release, then persisted the exact source bytes under the new name.
With one worker, Pool B's sync waited; with two, B synced before A was
released. Both Pools reopened read-only with the exact synced data.

The owner-loss test killed A while its worker was held, after the direct
read and B's sync had succeeded. A's sync disconnected. Read-only import
refused takeover while the worker held the import claim and left the
member unchanged. After the worker drained, A reopened at its predecessor
and B retained its synced payload.

The new path applies to one plain leaf of a new buffered file on the
opted-in singleton mount. The fixture used a native write to fund receipt
generations before the hold; unfunded work follows the earlier blocking
path. The owner still verifies the transfer and runs the normal file and
root durability barriers. The local session parks up to four requests;
read progress is not guaranteed once that queue fills. There is no
per-mount executor. This test proves overlap with the host write lane,
not general foreground read routing to a shared read lane. Power-loss
recovery and matched performance remain open. Keep the runtime on
`experiment/host-foreground-write`.

## Deadline and caller interrupt

With the worker held past the five-second deadline, `fsync()` and a retry
returned `EIO` before release. The live owner still served an exact direct
read. After that owner was killed, takeover remained blocked until the
worker drained. A read-only reopen recovered the exact predecessor.

A signal delivered to a caller blocked in `fsync()` left the request
pending until the held worker finished. The call then returned `EINTR`.
A retry succeeded on the same live owner, and read-only reopen returned
the exact synced payload.

## Mounted file reads on the shared read service

Two independent mounted Pool owners used the same read service. The
fixture held A's read worker before its first member transfer. With one
read worker, B's read waited for release. With two, B's read reached its
member and returned exact bytes before A was released. A's read then
returned exact bytes while A's write worker was still held. The original
write-width and rename checks passed, and both Pools reopened with the
exact synced data.

This path covers a clean, plain 128 KiB direct read on a `noatime`
singleton mount. The worker transfers the leased receipt and file frames;
the owner verifies them before replying to FUSE. A separate Pool-level
test rejected a corrupted payload after transfer. Buffered and transformed
reads still use their existing paths. Matched throughput remains open.

### Mounted overwrite, truncate, interrupt, and worker loss

The fixture held the read worker before its first member transfer. In
separate runs an overwrite and a truncate of the same file synced while
the read waited. When the worker finished, the owner returned `EAGAIN`
instead of serving the withdrawn view. Live reads and read-only reopen
returned the new bytes and length.

A non-restarting `pread` returned `EINTR` after the worker finished. A
retry on the same handle used the service and returned exact bytes. Killing
the worker returned `EIO` and left the mount readable through its native
path. No complete status means the owner cannot reclaim that worker's
raw generation credit until reopen.

The deadline returned `EIO` while the worker was still held. The mount
served exact bytes through the native read path in the meantime. After
the worker sent terminal status, the same owner admitted another hosted
read. `HostedReadCustody.v` models this separation between replying to the
caller and retiring the worker's raw pin. These tests do not qualify
power-loss recovery or provider restart without a Pool reopen.

### Matched direct-read workload

The shared read path did not beat native TideFS. Five untraced runs per
mode and client count timed open, one aligned 128 KiB `O_DIRECT` read,
byte comparison, and close for 16 files after a fresh writable import.
Both TideFS modes used the same binary and a 512 MiB file-backed
singleton. The OpenZFS control used 128 KiB records, BLAKE3 checksums,
no atime, no compression or dedup, and standard sync. On each OpenZFS
run, per-Pool kernel counters confirmed 16 direct reads and 2,097,152
direct bytes. All runs verified the same 2 MiB again on read-only reopen.
The benchmark did not flush the host page cache or claim cold device I/O.

| Clients | Mode | Median MiB/s (min–max) | Median file p95 | Median `pread` p95 |
| ---: | --- | ---: | ---: | ---: |
| 1 | Native TideFS | 122.75 (116.59–125.64) | 1.64 ms | 1.13 ms |
| 1 | Hosted TideFS | 96.77 (93.84–99.89) | 1.98 ms | 1.52 ms |
| 1 | OpenZFS | 316.18 (273.15–325.51) | 0.71 ms | 0.40 ms |
| 2 | Native TideFS | 148.68 (146.90–151.34) | 2.33 ms | 1.89 ms |
| 2 | Hosted TideFS | 138.11 (126.45–140.77) | 2.44 ms | 1.95 ms |
| 2 | OpenZFS | 474.63 (469.51–477.66) | 0.90 ms | 0.43 ms |

Separate traces confirmed 16 worker completions for one hosted client and
6 for two clients on the same mount. Native controls recorded none. The
adapter admits one hosted leaf at a time; requests that do not qualify
can take the native path. The two-client timing measures that policy,
not full hosted scaling. The one-client `pread` latency increased while
open latency stayed close. This locates the difference within the read
call, but does not measure each step's cost. Before adding worker depth,
measure owner-side manifest and receipt work, the descriptor handoff,
and copies into the reply. Keep the runtime off `master`.

The VM ran Linux `7.0.0-44-generic`, with OpenZFS user tools
`2.2.2-0ubuntu9.5` and kernel module `2.4.1-1ubuntu5.1`. One OpenZFS
single-client window reported 14.3% steal; all other timed windows
reported zero at the kernel counter's resolution. These short
file-backed runs do not establish device throughput or write performance.

### Where the single-client read spends time

Five instrumented runs per TideFS mode used the same single-client
workload. In the hosted arm all 80 reads finished through the worker.
Both modes verified every byte on read-only reopen. These measurements
locate work inside TideFS. The uninstrumented comparison above remains
the throughput result.

| Stage | Median per read |
| --- | ---: |
| Native FUSE read entry through reply | 620 µs |
| Hosted FUSE read entry through reply | 927 µs |
| Hosted entry through post | 111 µs |
| Hosted post through owner's collection call | 175 µs |
| Hosted owner collection through chunk decode | 596 µs |
| Worker transfer and output seal | 109 µs |
| Owner output allocation and copy from memfd | 27 µs |
| Owner raw payload frame verification | 285 µs |
| Owner comparison against the placement digest | 88 µs |
| Owner move of the verified payload to the start of the buffer | 6 µs |
| Owner chunk verification, decode, and range extraction | 123 µs |
| Owner hosted FUSE reply send | 34 µs |

The worker stage lies in the wait for collection. The copy and
verification rows are subdivisions of the owner stage, and medians do
not add. Marker logging can inflate the surrounding intervals. The
owner's frame verification costs more than the isolated memory copies.
Adding workers cannot make those checks faster for a lone reader, and
this trace does not show pool saturation. The earlier [worker-verifier
trial](HOSTED-WORKER-READ.md) moved the cost without closing the
performance gap. Keep the prototype private. A new read design must
reduce work on the verified byte path without weakening the record,
receipt, chunk, or live-view checks. Give bounded Pool writeback and
reserved dataset intent logs priority over another worker-width trial.

| Item | Revision or SHA-256 |
| --- | --- |
| Runtime source | `280c239ffb9c1174517a79fabf1652b9e9586057` |
| Mounted fixture | `b5c3ec0f0b715a1c8d25232e89f0d721a3503d42` |
| Linux CLI | `fac30343e493c6bb16f72d631dfff57ef273af12e05042872e16912a727ab287` |
| Linux writer | `6c248f312fe0813e3f34ca1e433fae10f132b3eec73976d644133ecf6804c2b9` |
| Success and fault log | `891ae3f154f9c885bbac3ff219dcf53d72a6af6def3754a761beafa19594f619` |
| Split transport source | `c625f0b3327895a1db4d2f60d63a0e2b5f3d5b21` |
| Two-Pool fixture | `cb3369456bb3834361b78c0b24303c6feb8e350a` |
| Owner-loss fixture | `eaefa97210d4ce6032a059ac03f82d04ca7eaf13` |
| Linux CLI, split transport | `9690d057e009d9ae24c49f10183c655df7e9e2fc91171f8ff71aeff1ca91d227` |
| Linux writer, held transfer | `db4b5adb44df05e0eb485a133841d88b14c677af43ea19860bb6ffdbe5fab33a` |
| Split transport success and fault log | `f563bd2b6f878eb613764af66729e12bfb0a7429014e7decdf12bbc36d47a288` |
| Two-Pool log | `01d742dc1005d5fc54a7b1f582851809e1c1545d21c2cf0ff87f6388f4766986` |
| Owner-loss log | `ae0740d171bb66f1783c68ea8c08a2e3e00a50c3f5c660a6e89d6e4cb3b4d2ae` |
| Private reservation source and fixture | `268bc65011ae85daaa9d9546215b0ba2759eea9c` |
| Linux Pool test | `e5aa721b778e12c7424d7ca9d7c661f159cab8564727bd24f9e3922c21a369ee` |
| Linux worker, private reservation fixture | `075762141ff3cc9488ad11e9a4e63331245eae9f59212a45523dbe5ea5a20427` |
| Private reservation and readback log | `ad0b1553204b75088d28aca16597596571667a1d3bc6297509152fed57a15bba` |
| Mounted private append source and fixture | `fe3fca34604cdc6f50814a38b553e446b003b2a5` |
| Linux CLI, mounted private append | `269a94e15678dc2f041363b6893e413cc66b7d6d2d4a948167b7ddd3874830bd` |
| Mounted progress and owner-loss log | `5605862e9fbe2c2c0a72945fa65bf84dd8db4dbda0e48d7a09cbb219d213d412` |
| Deadline and interrupt fixture | `bbf785baf8fd28f0e540b135a8a102b686b31d97` |
| Mounted deadline and interrupt log | `869a62623c1734d5ef02b9b9cf37ff3f4e52df53e7e5d0501d655a66ff611ea6` |
| Mounted read runtime | `e1a1b0a78ef0bc1f728f0917d2dbb0c0e1309af8` |
| Mounted read-width fixture | `0a0f96072a6af4402732811412f880de7333eb14` |
| Linux CLI, hosted file read | `0e76ddb0a0d8f1037f7e34b361d7b2a348f5da6809325320706f4253b0415a9e` |
| Linux read worker, width fixture | `dea8f4bd6e52d68e9be44ae337e114607c280234019365909005ba13b5a4a6dd` |
| Mounted read-width log | `91089131176812e5da495358aa5cecb1ca317e9c4b6cde1c9b7e33dd5c18997a` |
| Pool read success and corruption log | `edddc39797d3192ec9bfc9a17acb09470ce473c03480678028f7491713b00bcc` |
| Hosted read retirement runtime | `bb356c48cb0f5054c69970b317d0ac7d414b2e16` |
| Hosted read lifetime fixture | `3f815592b3774c287d67502a44acffc7ce06e7df` |
| Linux CLI, hosted read lifetime | `943a97ebec423e592c42a63d2d3185422dd7a5ee2596e2565b04924273f9e7b1` |
| Linux worker, hosted read lifetime | `54add34e26b72ee16cf88282bae2ea49376940b1bfd3f1664073f5fc2a9fdafe` |
| Mounted read lifetime log | `1a60d4a54ba5abfa69246ae510332ec633e18db97c6eacaa2458fa50c9049fcb` |
| Rocq read custody model | `d2fb2ea4b21cdd017deb36601faa1d136a7db267` |
| Aligned direct-read fixture | `189c4e2cf03da16f59b8797352f0b3393be40f12` |
| Clean Linux read worker | `39c3edf86d40cb0e9623b3b32e709aca63c91bc05ebf5043a8df75b9837fb4f0` |
| Matched direct-read log | `e4359885b466d7eff31c1bb63f489f9459fce6174cf2009da61450dd6632ddc4` |
| Direct-read phase fixture | `5e0b3aa4cff6bf9ea456915093e8913e8f118396` |
| Instrumented Linux CLI | `bb00d2433a47254d8cdaf0fb8d50d9f986a9a4433cac203063a6d99c00f0e2ec` |
| Instrumented Linux read worker | `ceee31c6f043636d3f48cf7e5cee18b7214c174d8f6a59b36b6d2f2bfd272a1a` |
| Direct-read phase log | `901e86e1e9659014b5993177e1625a9b12ca8d4cae57a4e0204aeaabd06b26e8` |
