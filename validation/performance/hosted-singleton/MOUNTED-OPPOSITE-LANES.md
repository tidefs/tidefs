# Mounted read and write capacity under opposite lane saturation

Two separate Linux FUSE Pool owner processes used one host provider
with one worker per lane. Each Pool had a fresh 128 MiB disposable
singleton member, an already selected detached file, and an empty file
for the next write. The ordinary buffered reads requested 4,096 bytes
at file offset 11. The ordinary buffered writes used 64 KiB and called
`fsync`. Both mounts stayed live through the holds.

| Held worker | Completed on both the held and peer mounts before release | Same-lane control |
| --- | --- | --- |
| Write worker before A's `fdatasync` | Both reads returned exact bytes. The provider trace observed the selected frame reads on both members. | B's write reached FUSE but did not reach its member. |
| Read worker before A's member `pread64` | Both writes and `fsync`s returned. The provider trace observed both writes to their members. | B posted to the provider but its member read did not start. |

After release, both pending requests completed. In each run, a cold
read-only reopen returned all four test files and both guards
byte-for-byte. The provider trace, not just application progress,
separates this from a native I/O fallback or a kernel cache hit. The
fixture asked Linux to discard the clean cached pages before issuing
the test reads; it also required the frame read to reach the provider.

This test holds a provider worker before a syscall. It does not show
progress across a stalled physical device, quantify throughput, or
qualify ordinary append payloads and sustained allocation. There was
no runtime or format change for this validation.

| Item | Revision or SHA-256 |
| --- | --- |
| Private runtime | `465cc06518239f10b7ca772039d10c5c0aa33ca6` |
| Private fixture | `254c83195c3698af272816974d624d4eb0a6b981` |
| Linux `tidefsctl` | `23b0f129196037a05bc3012ec4b0a76fff62e590242ee03d21e3575b68e22fbe` |
| Linux provider | `3577a896ae78d941f2ccd50b764ad50d2468fa3aec7b7a760eeccaede694dc8c` |
| Retained log manifest | `02f886dc82db5ac8fa1da8e96b2b983cbd5a3a5f7744f96ba8ba98c68fdf323b` |
