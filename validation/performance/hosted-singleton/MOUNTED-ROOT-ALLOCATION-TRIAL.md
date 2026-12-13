# Mounted detached file allocation trial

This experimental format is for fresh, disposable regular-file media only.
On an isolated Linux test host with `/dev/fuse`, build from this branch:

```sh
cargo build --locked --release -p tidefsctl --features root-bound-allocation-trial
```

Run `mounted-detached-file-allocation.py` with the resulting binary and an
empty scratch directory. Run it as root inside a private mount namespace,
with an empty tmpfs at `/run/tidefs` and scratch-local `HOME`,
`XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and `XDG_CACHE_HOME`. The runner creates
its own member file and unique Pool name. Do not run it against live Pools.

The Linux run at `dcb04ebc9` wrote an ordinary 128 KiB FUSE file and synced
it. A snapshot kept offset 129622016 at birth 7 through export and remount,
and a sibling was allocated at 129757184. After the snapshot was destroyed,
a new write reused 129622016 at birth 4114. Both files returned exact bytes
after the final clean remount. The filesystem-engine test also checked
that each `sync_inode` advanced the canonical Pool generation once.

## Process cuts during mounted snapshot deletion

To run the recovery cases, build the existing selector fault interposer from
this checkout and pass its absolute path to the runner:

```sh
cc -O2 -shared -fPIC validation/selector-activation/fault.c -o /absolute/qa/cuts.so -ldl
python3 validation/performance/hosted-singleton/mounted-detached-file-allocation.py \
  /absolute/qa/tidefsctl /absolute/qa/scratch --cut cut-first --shim /absolute/qa/cuts.so
```

Repeat with `--cut cut-second`. Run both in the isolated environment above.
The interposer stops the foreground owner immediately before the specified
selector write for this member. The interrupted destroy never reports success.
Read-only FUSE import checks which view survived. A fresh writable import then
writes and syncs a file, and the runner checks the actual member offset and birth.

| Cut | Owner exit | Recovered snapshot | Offset and birth of next write |
| --- | ---: | --- | --- |
| Before first selector copy | 192 | Present; extracted bytes match | 129892352 at 8209; original 129622016 at 7 remains intact |
| Before second selector copy | 193 | Absent | Original offset 129622016 at new birth 8211 |

Both recovered the unrelated sibling unchanged. Each run checked both current
files after another clean remount. These are Linux process cuts on file-backed
media, not power-loss tests. Independent reader lifetime, host-wide capacity,
and matched performance remain unverified.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Tested implementation | `dcb04ebc9f5ed289d72190c48ff10637d3a84844` |
| Linux CLI | `1ca31608a23f6421d0c4194b849a0b0cbda8b73d9bd70a7881a680130890362c` |
| Selector interposer | `4550e765abc202a2c51ecbf0f1762a465939498de0629397d04b6ab7c754009f` |
| Cut runner | `975ca1d0c15f2b52289ebef41677e4ef596c282c533cf570019485844f3b5123` |


## Mounted scrub detects damaged bodies

Run the same fixture with `--scrub`. The runner flips one byte in the selected
body on its disposable test image, then puts the byte back. No repair is
requested or attempted.

- `snapshot scrub` passed on the retained birth, reported the checksum error
  after the byte changed, and passed again after restoration.
- `pool scrub` checked four blocks after reusing the slot. It reported one
  unreadable content chunk when that new birth was damaged. The sibling file
  returned its exact bytes. All four blocks passed after fixture restoration.

The live scrub diagnostic correctly reports the checksum error, but its
placement field still says `receipt-missing` for a detached birth. That label
should distinguish a damaged body from a missing allocation reference.

| Artifact | SHA-256 |
| --- | --- |
| Scrub runner | `f2d1b4cf9fa096b49c09662142c50c109b4e17a6b1ae4f481e8da838b292b48d` |
| Linux scrub run | `7a2bd73c09cc8c5c4d59652c6c3a655555f87d75f44f9b3ac00dd1610c56b8d5` |

## A held read prevents reuse after root release

The Linux filesystem-engine test takes an exact read plan for a selected
128 KiB body and hands it to a separate thread. The owner truncates the file,
deletes the last snapshot, and syncs an unrelated file before releasing the
reader. No selected root still names the old body, but the unrelated write
uses the next slot. The held reader verifies the original bytes. After the
read ends, a new write reuses the old slot at a later birth. A new read using
the old key and birth is refused.

The FUSE-facing path now selects and pins one aligned chunk under the Pool
owner, releases that owner for positioned I/O, and rechecks the live inode,
dirty state and open handle before returning data. The ordinary FUSE adapter
still holds its outer engine lock across the read. The held-read test does
not go through that adapter. The mounted regressions reran both selector
cuts and both scrub cases with the new binary; they do not prove same-mount
progress while a read is held. Use the existing shared host READ path for
that test, without introducing a per-mount executor.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Read pin implementation | `691b503b341f738cb39bfc13eda047edfeeb8de6` |
| Linux filesystem-engine tests, 3 passed | `eb4509528f016fa4c8572dbc11ad449d9dc11710` |
| Linux engine test log | `69d95eb9b0b84ca146e597e2ef5d8af0248d2bb51f7417897ee50aff38d350cf` |
| Linux FUSE regression log | `42f55884bd7431e6201452477f131159470451fa61d6ef18c284dd99085cfd11` |
| Rocq lifetime model, nine closed checks | `8bf18aae43edc120d95ea6d610c58611eefa8c99` |

## Shared host READ holds the slot through timeout

On the combined experiment branch, a single host READ worker transfers a
pinned, selected detached frame. The worker receives only the bounded read
location and the import fence. The Pool owner retains the exact slot pin,
checks the returned frame and digest, and rechecks the live inode and open
handle before accepting the bytes. A timed-out reply does not clear the pin.
A lost or incomplete terminal status leaves the slot charged until reopen.

To reproduce, build the CLI and host reader together:

```sh
cargo build --locked --release -p tidefsctl --bin tidefsctl \
  -p tidefs-local-object-store --bin tidefs-host-manifest-read \
  --features tidefsctl/root-bound-allocation-trial
```

In a disposable copy of the source, run
`python3 validation/local-read-progress/instrument-read-provider.py . --detached`.
Build `tidefs-host-manifest-read` from that copy with
`-p tidefs-local-object-store --features root-bound-allocation-trial`. Pass
its path as `--provider` to the mounted runner. Use the uninstrumented CLI.
Run the fixture with `--held-read stale` and again with `--held-read timeout`.

In both Linux FUSE runs the worker stopped before reading the frame at
129622016. An overwrite and an unrelated file write on the same mount each
completed `fsync`, at offsets 129757184 and 129892352. The stale read returned
`EAGAIN` after completion; the timed-out read returned `EIO` before the worker
resumed. The old bytes remained intact in both cases while custody was held.
After another request succeeded through the same READ worker, the next writer
reused 129622016 at birth 4135, replacing birth 7. A read-only reopen verified
all three live files.

This test qualifies one aligned 128 KiB clean direct read on the experimental
singleton. The two writers used ordinary FUSE and the original Pool publisher.
They did not run through a host WRITE worker in this test. The tests below
cover shared direct-read capacity. Buffered reads and matched performance
remain unqualified.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Combined implementation | `6035fd0b4b2a07b2a85af7762c1bdf28af3aa418` |
| Linux CLI | `b4b593aba908adf12cb400e91f86d2faf86866c7711d6860fff318781fce5373` |
| Instrumented Linux READ provider | `a3224a755b17da0db4a82f1b940dfa02fd0d70996c64c70640ed09d5b95a3ca6` |
| Held-read runner | `89dfbe5195af177a783033d2df4275cf4a60af238b85f52d69c74b3c0cb2f86f` |
| Linux mounted held-read run | `990e4927475e97255acb382a9a56e9f7d0bbaa41243b03f0b7ee749ca79fb961` |


## Two Pool owners share detached READ capacity

Run the same fixture with `--read-width 1` and `--read-width 2`. Each run
starts two foreground Pool processes on distinct disposable members. Both
submit through one host READ service. The worker holds Pool A before the
media transfer. Pool B's request waits in FUSE at width one and completes
before A is released at width two. The provider reports a transfer for
both members, and the fixture checks each returned payload in full.

| Artifact | SHA-256 |
| --- | --- |
| Cross-Pool runner | `8af7e26b0719ddbf2429ef12f3a0833db5082786015f1668364554602f1e1406` |
| Linux mounted width run | `a7d7441dde703892676f55dd989d7793a8270565c94cde54e13516112cc529fc` |

## Shared WRITE transfers a body before the Pool selects it

The Pool reserves a free detached slot and sends one framed body to the
existing host WRITE service. After transfer, the Pool syncs and reads back
that exact frame. The normal file commit then selects both the file and its
allocation. The worker does not write root selectors or append a receipt.

To reproduce, build the CLI and `tidefs-host-append-write` with the same
features as the READ trial. In a disposable source copy, run
`python3 validation/local-read-progress/instrument-append-provider.py .` and
rebuild the worker. Use that worker as `--provider` and the uninstrumented
CLI. Run `--held-write success` and `--held-write owner-loss` separately.

- Before transfer, both selector copies were unchanged and file `fsync`
  had not replied. A same-mount read on a previously opened handle returned
  the exact unrelated file bytes.
- After transfer and `fsync` success, both selectors changed. The new
  body occupied offset 129757184 at birth 4100. Read-only import verified
  the acknowledged content.
- After a process cut, the worker still wrote the reserved frame, but
  neither selector changed. Read-only import recovered the empty target
  and the exact unrelated file.

The trial covers one fresh, plain 128 KiB buffered write followed by `fsync`.
It holds other mutations during the transfer, and it does not qualify
same-Pool write/write concurrency or power-loss recovery. Opening a new
read handle during the reservation can wait; the passing read used an
already-open handle.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Linux implementation | `e817863706ebf0d841934d6cae69720922876953` |
| Linux CLI | `146dd830790a58dd19d936a72c9bf8b10254841ad38001cbf5840108a0be1ec1` |
| Instrumented WRITE provider | `ae8090fbc66dd5399331a519ec98961ce946d8c427c2b6acc261cba9300ed13d` |
| Linux runner | `0d67ddaa9bddb98c74842fb1418d13019d6666145bc90fef488f80a163301f31` |
| Linux mounted log | `f674960234ae1fb89d49639f944be078e171a65a4bb7a468aa81801abe90ed7c` |

### Two Pool owners share WRITE capacity

Run `validation/local-read-progress/host-append-width.py` with the CLI, the
instrumented WRITE provider, a scratch directory, and worker width `1` or `2`.
Pass `--detached --read-progress`. Each mount has its own Pool owner and
member; both use the same WRITE socket. The runner checks the actual slot
against the neighbouring guard frame on each member.

At width one, Pool B's `fsync` waited until Pool A's worker was released.
At width two, Pool B synced before A was released. An already-open direct
read on A completed before release in both runs. Both Pools reopened with
exact payload and guard bytes.

| Artifact | SHA-256 |
| --- | --- |
| Cross-Pool WRITE runner | `f47cd2b055069ee9cb2ebad246b57fd435724d4880765c351c232b340313ef96` |
| Linux mounted WRITE width run | `d02f8b70140973bf22fc7dccaa01ace1ee7841beffda75ad5878577ea56b0690` |

With the separate READ provider running, repeat the width test with
`--host-read-provider /absolute/path/to/instrumented-read-provider` and set
`--read-width` to the same width. Both READ and WRITE width controls passed.
The READ worker transferred A's exact guard before A's WRITE worker was
released. Both Pools still reopened with their exact bytes. This check covers
only the qualified direct READ and fresh buffered WRITE paths above.

Combined READ/WRITE width log SHA-256: `9c28305629f9d7617c15d45819a67ab129e0fd4689247375f2c3821d80c378b5`.

### Timeout and owner loss do not return member custody

Run `--held-write timeout` with the same provider. The file `fsync` and its
retry both returned `EIO` while the worker still held the slot. Neither
selector changed. After stopping the owner, a fresh read-only import refused
with delegated member I/O still in flight. The owner-loss test without the
timeout also checked this refusal. In both tests, the worker then wrote the
reserved frame, and the next read-only import recovered the empty target and
the exact guard file.

| Artifact | SHA-256 |
| --- | --- |
| Timeout runner | `338b27f0691679d7b6734ed1404d5597489fd62166d09bf88691460f33773d6c` |
| Timeout and import refusal log | `ac17f9002928e9e2521c7facb53142b8b79cdcef6550b065dbdf13befe48ba7e` |

### A held slot does not own the append frontier

The detached worker now reserves its physical slot instead of taking the
raw append reservation. The filesystem engine test holds the actual shared
WRITE worker at slot zero. No selected root or pending filesystem write
names that body. An unrelated inode sync selects a file at slot one and
advances the Pool generation once. After the worker returns custody, the
next inode sync reuses slot zero. Read-only reopen verifies both files.

The Linux FUSE timeout, owner loss, and shared width controls passed again.
FUSE still parks mutations while the hosted `fsync` is pending. The engine
test does not suspend an accepted dirty buffer: the current filesystem
commit drains all dirty buffers before publishing. Removing dispatcher
parking alone would let the next file sync re-materialize the held file
through the ordinary drain. The next step is to separate the admitted
write from the set of ready changes that the publisher may select.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Slot reservation implementation | `91c1e46cdac7650e84e75290b39c7e945d93333d` |
| Linux filesystem-engine tests, 4 passed | `294af99a5149e7f280197450fd45f1c9d4d634e7` |
| detached-slot-tests log | `34e26e03f33a05691364e7134644debe201e6415e49b7d521c8e1b54ac62db8c` |
| detached-slot-mounted log | `2931ebcf97dd31efc9eeaa9b968d756e56d9b7172ce367d400cfe720120c01fa` |
| detached-slot-opposite-lanes log | `1c49ede5ed0d81d2cd9b5125236524fa1d8a5083cce122a277975cc45ae8fb82` |

### Two fresh writes on one mount

Run `mounted-detached-file-allocation.py` with the instrumented WRITE
provider and `--write-ingress success`, `--write-ingress owner-loss`, and
`--write-ingress width-one`. The fixture enables the experimental WRITE
at ingress rather than waiting until `fsync` has a dirty buffer to drain.
It holds A at a known member offset and uses a different inode for B.

With one shared WRITE worker, B waited. With two, B completed its write
and `fsync` at offset 129892352 while A's write was still pending at
129757184. A still appeared empty and neither file used the other's slot.
After a process cut, a new import refused while A's worker still held
custody. When the worker finished, read-only import recovered only B's
new bytes. In the success case, both files reopened with exact bytes.

This path covers one plain 128 KiB write at offset zero into each of two
previously synced empty files. It does not isolate a write already
acknowledged into the ordinary dirty buffer. Other writes, power loss,
and matched OpenZFS performance remain unverified for this path.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Linux implementation | `4a092678cf00bdf3a2a27642a186981d27b958b8` |
| Linux mounted log | `4a63354c9600b409495820eb88185865fbdc36929cbf0a902a475c520b34cd70` |
| Linux CLI | `0f6caee6cd6a3d1483f25e68f36b19d937a88f802a40542362084721f8e924f9` |
| Instrumented WRITE provider | `0db9afdb835bc74f49ad49d3eee0469978f6978d8d67be1b74a4df4dc718ff72` |
| Linux runner | `052978ab59f1313db4e0b43cdd3c78d7c05806fa4ad69bd62c7acdaa55f5b2cf` |

#### Timeout and interruption at write ingress

Run `--write-ingress timeout` and `--write-ingress interrupt`. Both cases
first completed B's `fsync` while the worker still held A. A timed-out
`write` returned `EIO` without changing B's selected root. After owner
loss, import still refused until A's worker released custody. In the
interrupt case, the worker returned its result and A's write returned
`EINTR` without selection. Read-only reopen verified B and the guard, and
A remained empty in both cases.

Same-inode namespace and metadata changes remain unqualified. The separate
`chmod` and `rename` probes returned `EIO` while A was held, rather than
completing the metadata change and then rejecting A's stale body. Keep
that race outside the passing matrix.

| Artifact | SHA-256 |
| --- | --- |
| Ingress runner with timeout and interrupt | `d77ea2848c472c107d6ac667e3e8a6b69da15adf60b253107c78d778ce050e1a` |
| Linux ingress regression log | `f1eff2ef7b9e36834b0bacbefd703cab7cd6deeda7426aced01ab08c4940e57a` |
| Linux `chmod` probe log | `325a37c178db5169b50e3914ab37fdf6b5e848d0efca1737a6b97d0a2700a7cc` |
| Linux rename probe log | `45afebb588b5e7e18a32618a4a7745af80929b01c96868c9c80d7253b9147e99` |

#### Scrub checks the selected body

Run `--write-ingress scrub`. After both writes completed, the mounted Pool
scrubbed all six blocks clean. Changing one byte in B's exact frame produced
one unreadable content chunk with a checksum mismatch. The same-mount reads
of A and the guard returned exact bytes. After the test restored the byte,
scrub found all six blocks clean again and read-only import verified all
three files. This is a detection test; no repair ran.

| Artifact | SHA-256 |
| --- | --- |
| Linux ingress scrub runner | `ab3748a6962dfe868a0e98ce1422a7952d689f5f614aececa5d5d5a917dd63de` |
| Linux ingress scrub log | `65736bcb6f977849550dbf0c87661469de66e871e8812094f718ff800558a5eb` |

### Buffered cache misses use the same READ service

With the detached READ probe, run `--buffered-read --read-width 1`,
`--buffered-read --read-width 2`, and `--buffered-read --held-read progress`.
The client opens files with `O_RDONLY`, without `O_DIRECT`. The probe holds
one selected leaf on a cache miss. An ordinary write and `fsync` on a
sibling inode finished while that read was pending. Releasing the worker
returned the exact original bytes; read-only reopen verified both files.
On separate Pool owners, B waited at READ width one and completed before
A's release at width two.

This path covers a clean whole 128 KiB file on a `noatime` mount without
writeback caching. A dirty overlay takes the ordinary read path. Linux
buffered overwrite probes did not reach the same-inode stale-completion
check before the read deadline. A separate buffered timeout probe returned
exact bytes while the worker was held; the test does not attribute that
result to a particular kernel retry. Direct stale and timeout controls
still passed, including reuse only after terminal custody.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Linux implementation | `b0dd0ac0fdd57649c9ea6b642a2fd458b202ab9d` |
| Linux CLI | `7a2e06a3e36e31d0ae95e9be0196130b368d436378b47e6d7a7e979b015385e6` |
| Linux READ probe | `a3224a755b17da0db4a82f1b940dfa02fd0d70996c64c70640ed09d5b95a3ca6` |
| Mounted runner | `78ddfc3940dbbc91e58d1a595a1965731f317d920d53395cb7bcfc47fe40e4c2` |
| detached-buffered-sibling-v2 log | `3796a05d3199b6a98fc74310b48764b3a215eace5f665ef4904dd97d3053e18a` |
| detached-buffered-width-v2 log | `6813fa0ee0e8f12e5b06d4d52f42c194736e2292773bd18f058e63c12cb6c800` |
| detached-buffered-direct-regression log | `58df04452e688ed76d63df013d0be36c2f7078aa5bdec5add9c73eb0c394b147` |

The combined READ/WRITE width fixture also passed with `--buffered-read`.
The shared READ worker served A's buffered guard while the separate shared
WRITE worker still held A's file sync. Both Pools reopened with exact bytes.
Combined mounted log SHA-256: `973e32c3feefce9a72b1ff89f30022d40df30c5f0ba8fe396b39bc1e5336353e`.

### Two buffered reads on one mount

Run `--same-mount --buffered-read --read-width` at widths 1 and 2. The
instrumented READ worker holds the exact slot for A. Both files live on the
same member. At width one, B waited until A was released. At width two,
the probe saw B's frame and B returned exact bytes while A was still held.
A returned exact bytes after release. The carrier uses two bounded
continuations and independent terminal descriptors, not another executor.

The cross-Pool width, opposite-lane, and direct stale/timeout fixtures also
passed with this CLI. A read that times out keeps its slot pin until its own
transfer retires; completing B does not retire A. The width test does not
establish a throughput improvement.

| Item | Revision or SHA-256 |
| --- | --- |
| Linux implementation | `2c4c7d6264a362c3aede65a6af99d31caea5b132` |
| Linux CLI | `4138484d5cdde759a854e6ff61c1a5458b374723cd59ffa54e9e3f567337c9a2` |
| Linux READ probe | `d639305e3e35e0d12b4161d27f2daa3b9a944a304d54ff7e38e6ec51988003f9` |
| Mounted runner | `65a6269991cf43882c4a4f69f781981ded4ea7f5c2e6175719f9e8884f6ab27b` |
| Same-mount width log | `72f15caa57a0db78d10f1c9a34048242bf2b74ce86f7b173039cd4a5b57a5a2c` |
