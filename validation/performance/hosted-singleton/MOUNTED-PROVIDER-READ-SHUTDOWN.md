# Mounted owner shutdown while a provider read is held

A mounted Linux FUSE owner posted a read of an ordinary singleton append
frame. The host provider stopped before its physical read. The fixture
aborted only the newly opened FUSE connection on the disposable 128 MiB
member. It did not release the provider or signal its worker during the
owner's shutdown.

The private candidate uses one 250 ms terminal wait budget for pending
reads at FUSE teardown. On timeout it fences the live owner, leaves the
append generation pinned in that process until exit, and makes mounted
close refuse clean export. The next process must independently acquire
the import record; the provider still holds it while the I/O is pending.

The owner exited with an error 1.125 s after the FUSE abort. Both the
failed owner close and a subsequent read-only takeover refusal left the
member unchanged. The provider was still alive at the refusal. Only
after the fixture killed the provider did read-only takeover succeed.
Cold reopen returned the original file and guard byte-for-byte.

On the same candidate, the mounted append worker-width and corruption
checks, terminal release with clean export, live checkpoint pressure,
and strict same-inode overwrite rejection also passed. This does not
bound normal unmount of an application-held file, a stuck kernel FUSE
teardown, or provider I/O itself. In particular, a provider whose I/O
never terminates still blocks takeover by design. No product runtime or
format changed.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `a93270dc98871afb8537c942b08dc8bb08c9e4fa` |
| Hung-provider fixture | `440593a44936bf8bb7ccd5a4646e83505adc5388` |
| Regression fixture | `20a728df3db5406e86df35192c740ca32fb719a1` |
| Rocq ownership proof update | `f44cd7cf9` |
| Linux `tidefsctl` | `c8861cc0c79ae65f1363a00651bcdd3a0c6e99a1f2b394caba666aecab2d52c4` |
| Linux provider | `91ad530d088b0e2ae010b97f036a82d7b7532d6f8576c95b9719e89e0075c571` |
| Retained log manifest | `1be7974bbfa923b8c4989ea2eeaf588f1f77b445743ac6f1cb221ff3e802bfac` |
