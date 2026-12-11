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

The [mounted follow-up](CURRENT-FUSE-BODY-INGRESS.md) checks one pending
body and proves that a fresh same-mount request gets through.
