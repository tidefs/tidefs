# Stable detached body handoff on the current raw carrier

A private Linux build handed an exact body frame to a host process that
owns distinct read and write workers. The caller retained Pool authority;
the provider received only the member, sealed input, positioned range,
and open description of the current import record. The provider held
that description through write, `fdatasync`, and byte-exact readback.
The Pool could publish a locator and placement receipt only after a
successful terminal reply. The balanced configured worker counts here
are not a claim about a node-wide queued-byte budget or fairness.

The fixture used three disposable 64 MiB raw singleton images. It held
one actual provider `fdatasync` after a marked body write, then launched
a peer writer and a reader in independent Pool processes against the same
provider. With two write workers the peer reached its member and
selected its body before release. With one write worker it stayed
pending until release. In both runs the separate read lane returned
exact bytes during the hold.

The fixture killed the submitting owner while the provider still held
its body. Read-only takeover refused without changing the member image.
After the provider finished, the original predecessor reopened exactly
and the unselected body stayed invisible. This was an owner process cut,
not a power cut or a failure of the provider itself. The four locator
and three readmission regressions and the clean-export custody regression
also passed on Linux.

This raw trial does not qualify same-mount ingress, mounted shared reads,
recovery after both selector-copy cuts, physical reuse, or performance.
Return to the FUSE request loop with a pending reply so it can dispatch
other requests before the body completes. Reserve a disjoint range under
the Pool, then post and wait outside the owner. Revalidate before
publication; a dropped or uncertain job must not free that range. Only
then repeat the [mounted hold](HOSTED-BODY-WAIT.md) on this carrier.

| Item | Revision or SHA-256 |
| --- | --- |
| Carrier base | `e11dc196e` |
| Private runtime and fixture | `35e3165b567356f5e035f1bff092e91aacb189f4` |
| Rocq terminal custody model | `dedf7adf5` |
| Linux host provider | `e6d77da0594858753dd98313cbc97369df2dd5dc51db32dd10704b00d8a15f9b` |
| Linux test Pool owner | `f68539979076cf4c530e0521e24a8abdc227f21a85ade1ff52f55bb7c6ec85a5` |
| Five retained Linux logs (manifest) | `30d1ab928a47e2fc46087ea833a69635f12f33009710862a5c927f012fe5eab7` |

## Keep the import through a delegated read

In two Linux pairs, an unguarded provider read outlived its owner: a
fresh read-only import succeeded while the provider was still held
before reading the member. Passing the exact open import record with
the read request made that import refuse until the provider finished.

The scratch build used the current Pool importer at
`tidefs/tidefs@ed39ef000` and the private provider from
`tidefs/tidefs@1d5f02ab7`. Each arm used fresh 64 MiB file-backed raw
singletons, two read workers and one write worker. The fixture held one
64 KiB positioned read in the provider and verified that an independent
Pool returned exact bytes through the other read worker. It then killed
the reader process and tried a fresh import before releasing the held
read. The guarded arm transferred `PoolImportOwner::retain_member_io`'s
open file description with the member and result buffer. The control
transferred only the member and result buffer.

After release, the original provider read returned and fresh read-only
imports verified the exact predecessor and object in both arms. Member
hashes were unchanged. The control demonstrates missing custody, not
corruption from a concurrent write: the fresh import was read-only.
The trial covers the shared provider and import boundary, not a FUSE
reply, completion-slot reuse, or reopening after provider failure.

For mounted EC, keep an exact import reference for every posted member
read until terminal I/O. Independently keep the raw leases and result
credit until collection or discard. A canceled reply cannot release
those resources while any member is still pending. Reuse the shared
read workers rather than adding one per mount. The next mounted trial
must also preserve both strict receipt observations and verify the
filesystem frame. No product runtime changed, and this result does not
qualify a performance gain.

| Artifact | SHA-256 |
| --- | --- |
| Scratch provider | `5370afea2ff6b8f5baea42160ce350291432cb84a47cc486718c405297de2d07` |
| Linux client fixture | `9994f241ab1b60032e57c0c30bb1b3ba025a34ceea84c23e8063c377df9ba61d` |
| Run log | `8501fbf96e8e99194f49ed8e95402e47bd75608d239857a2e9123b0d53442dbf` |
| Provider and owner logs | `806dc8b207541b75612ca4bdb1d9fa3f498d3d505ebdcaf657cd93b89385efab` |

## Drain a partly posted read group

In two Linux comparisons, an old provider read overwrote newer bytes
when the client reused its result buffer too early. When the client
waited for the old read's terminal status and discarded the failed
group before reuse, the next request returned exact bytes.

The scratch client reserved one slot with three result buffers and
posted the first 64 KiB read through the same provider as the import
custody trial above. The provider held that request before its member
`pread64`. The second submission failed at `connect` with `ENOENT`, so
it had sent no descriptor or request; the client did not try the third.
The guarded client kept the slot charged while an independent Pool
returned exact bytes through the other worker. Even after terminal
status, admission remained closed until the client discarded the failed
group. The next use rejected the old generation and verified all three
reused result buffers byte for byte.

The control deliberately bypassed the slot guard. The other worker
filled the same result buffer with new bytes before release; the held
read then replaced them with old bytes. The buffer was an anonymous
file in disposable QA, not member storage or a FUSE reply.

Rocq checked the partial-post rules in
`MemberBatchPlacement.v`. The Linux trial checks the provider's actual
buffer writes and a scratch client's admission rule. It does not
qualify a production slot allocator, a partially sent descriptor
frame, or mounted EC dispatch.

| Artifact | SHA-256 |
| --- | --- |
| Paired run log, Linux `7.0.0-44-generic` | `d9cd56dd7003e1a6197335130aede0e124bf03e49248b7741a299b127c26cf4a` |
| Scratch client | `3be869d1d042b93faa66e0ff648dd4534e2533ba4c6a23be245b0517b3d13e0c` |

The [mounted follow-up](CURRENT-FUSE-BODY-INGRESS.md) checks one pending
body and proves that a fresh same-mount request gets through.
