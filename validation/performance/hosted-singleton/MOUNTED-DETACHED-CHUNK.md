# One detached body in a mounted file

A private build wrote one chunk of an ordinary buffered FUSE write into
a separate range on a disposable 128 MiB raw singleton. The usual
filesystem content manifest named the chunk's actual Pool receipt
generation. After export, both read-only and writable imports returned
the entire file byte-for-byte through ordinary FUSE reads.

The fixture snapshotted the file, overwrote it, and exported again. A
read-only walk of the actual authenticated filesystem roots found the
one detached frame only under `root@saved`: offset `133685248`, payload
length `131116`, and receipt generation `7`. The root filesystem's live
file and a separately mounted filesystem and its same-name snapshot used
other objects. The fixture flipped one byte at offset `133686491` inside
the identified frame. The complete census and the old snapshot's scrub
then refused; the live file still read exactly and the other filesystem's
snapshot still passed. The probes did not change the image.

The private hook is limited to an explicitly named regular-file Pool and
one marked leaf. It reserves a range through the existing raw checkpoint,
installs and verifies the frame synchronously, then uses ordinary Pool
placement and the existing filesystem publication path. It never uses
the range for a second placement. This tests that a real mounted graph
consumes the locator, not working-set or allocator performance. The
ordinary reads exercised here can take the Pool owner; independent raw
read leases still do not interpret this locator. No production feature,
format, all-Pool scrub, reclaim, or allocation policy changed. The proof
separates exact leaf placement from the parent dependency; the mounted
run used clean export and is not an owner/provider cut.

Run the private release CLI and filesystem unit-test binary with the
pinned snapshot fixture and `--census-probe <probe> --detach-one` in a
private Linux mount namespace. Next, move the positioned body transfer out
of the owner, keep its exact range until terminal completion, and repeat
the [same-mount and cross-Pool hold](HOSTED-BODY-WAIT.md) on this carrier.
The [current raw provider trial](CURRENT-BODY-PROVIDER.md) tests terminal
body custody without the FUSE dispatcher.

| Item | Revision or SHA-256 |
| --- | --- |
| Carrier base | `65fdfa470` |
| Private pilot and fixture | `1d60e2668c95a0f84622b1ee297a253670d5bddd` |
| Rocq dependency model | `617e6aa37` |
| Linux CLI | `8fdc1bb35c584505b890d010ae73f4c4d32f93bb8aabc1bba4418c40aefdd914` |
| Linux census probe | `511498cbaf3d94512cd422066b22bb0144cca4fe9d3f12daa54c1352fb0bae9d` |
| Three retained Linux logs (manifest) | `0dc07e561c673268c64d3f8c9debaa48ed17ade6c91bea38e53ee3fcb2d079b2` |
