# Filesystem chunk preparation and binding

The existing writer now prepares the stored payload before binding its
inode, data version, and chunk index. The codec does not need those fields.
Plain bytes and compression fallback stay borrowed until the final frame
copy. The writer still invokes both steps in the same call. This change
starts no worker and does not change write admission or durability.

## Verification

The mounted test used plain, Zstd, and LZ4 policies on disposable Linux
FUSE. Each write contained a full incompressible chunk, a compressible
chunk, and a short compressible tail. The control and refactored builds
emitted identical complete chunk frames, including inode, version, index,
codec tag, and stored bytes. After `fsync` the test killed the writer with
its file descriptor open. The opposite build mounted the image read-only
and read back the exact file twice. Each codec was exercised in both
directions. This tests process loss and wire compatibility, not power loss
or worker throughput.

The focused frame tests passed with and without `data-policy`. They cover
borrowed plain input, exact identity binding, strict compression savings,
and policy refusal. `ChunkPayloadBinding.v` checks the field-level binding
model. The mounted comparison checks the actual byte representation.

To repeat the mounted comparison, run `run.py CONTROL CANDIDATE SCRATCH`
inside a private mount namespace with a private `/run/tidefs` tmpfs. Set
`SCRATCH` to disposable mounted storage. Build both binaries from the
listed source with `--features tidefs-local-filesystem/data-policy`.

| Input | Revision or SHA-256 |
| --- | --- |
| Control source | `ec445b1be8c28a9185657590b28f496db7e6da7c` |
| Candidate runtime source before rebase | `dbc1a2de1a8846e00a5d314dc71184fced7fb8bf` |
| Control CLI | `ef21c89e429bb7c549e3d2d6cdc6b4b0191069958d4f77d48201c82705f6d6a9` |
| Candidate CLI | `ad342a9cb79f0e2c7023750ee24a39736410bf9fc1fa9c48cc0012ad983541fd` |
| Mounted fixture | `49a7ee2f5b18ab5078d6fa9f4be9d9e6837fffc9712e22ce01a99847a42da407` |
| Mounted run | `fb87f35847898dec4eb29248b2d9262667ef49ed152c5d5535e63799a1e0426a` |
| Focused tests | `29264ffeeeb09411e9368f20661e9da8ad0ba6fde481190f367c5813c5d7c570` |
| Linux | `7.0.0-44-generic` |
