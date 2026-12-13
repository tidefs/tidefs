# Prepare a later FUSE write before the first checkpoint selects

A private Linux FUSE fixture prepared one 64 KiB write to a preopened,
disjoint file while an earlier `fsync` on the same mount was parked.
The external worker finished a checksum over the complete write request.
The owner verified the checksum against the retained bytes. Neither
`fsync` nor the later `write` had returned, and the Pool's member-write
count and selected root had not changed during that preparation. The
later file still had no dirty buffer or new size inside the Pool.

The fixture used the real FUSE `WRITE` request and the mounted checkpoint
code. It held the selected reclaim-page read immediately before `pread`.
The fixture kept one request outside the Pool: bytes, reply, abort handle,
and the preopened file's identity. Only after the first checkpoint
selected did the fixture recheck the handle and inode record and pass the
later bytes to ordinary owner admission. The worker received neither a
member descriptor nor an allocation or publication capability.

While the first mount stayed held, a distinct Pool owner used the same
one-slot external worker, then completed both of its own syncs. A cold
reopen of that Pool found both exact files. This shows shared capacity
across two owner processes, but it does not measure fairness or scaling.

## Process cuts

The supervisor killed the owner without closing its FUSE handles or
exporting the Pool. All three cuts recovered an unchanged guard file.

| Cut | Earlier file | Later file |
| --- | --- | --- |
| Worker done, first checkpoint still held | Exact predecessor | Empty |
| Earlier `fsync` and later `write` returned | Exact new bytes | Empty |
| Both `fsync` calls returned | Exact new bytes | Exact 64 KiB |

Cold read-only import checks the selected image without running writable
replay. These results do not test power loss or writable import recovery.
The existing parked reclaim tests also passed: a damaged page returned
`EIO`, a kernel interrupt returned `EINTR`, and deferred cleanup and
retained import custody survived the hold. Those tests interrupt the
first `fsync`, not the parked successor write.

The fixture deliberately limits each Pool to one qualifying request.
It hashes the whole request in the shared service, then repeats the hash
in the owner to check the reply. It does not stage a content frame early
or remove production work. It also rejects collection if the first
checkpoint failed or the worker reply is not yet ready. This is a private
ordering test, not a production queue or performance result. For the
production trial, retain the input across completion and settlement in
either order; then measure the work the owner no longer performs.

## Reproduction pins

Build the fixture with `cargo test --release --locked --offline -p
 tidefs-local-filesystem --lib --no-run` from the validation branch. Build
`validation/performance/hosted-singleton/hold-reclaim-page.c` as a Linux
shared object. Run `validation/mounted-successor-ingress/run.py` from
that branch with the test binary, shared object, and disposable scratch
mount. Use a private mount namespace and a private `/run/tidefs` tmpfs.

| Input | Revision or SHA-256 |
| --- | --- |
| Base | `4a505fca0804bbbae4288d7c32c635e8edb5b321` |
| Branch `validate/mounted-successor-ingress` | `3582e8a9e2466a0ce76e341a78315c5f66d68f43` |
| Test executable | `a36b55ae799de5dea89083f5cd253f9c6b21055e8d1df3ec70e70993bc60e427` |
| Fault shim | `368147907b68b1ac940363760dfbb39f2876a030c9f3bd347b6ce7bdbcccb084` |
| Cut and peer log | `927b79a68b098da17e9de4dadeb1aad14ec73ce1db6c94774edce85443ed1adc` |
| Parked reclaim regression log | `3b57a3479dcc239e20d42f7d96e94e5dfc9d00281698c9153b32ba89f60366fe` |
| Linux | `7.0.0-44-generic` |

`MountedSuccessorIngress.v` on the same branch models the separation of
preparation, first selection, successor admission and successor selection.
Both stated properties closed under the global context. The mounted test
checks the actual request path and bytes.
