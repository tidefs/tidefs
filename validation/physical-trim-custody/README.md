# Retain the Pool import through delegated discard

A worker that inherits `PoolImportOwner::retain_member_io` blocks a
replacement writer after the requester dies. Three Linux pairs exercised
the fixed-roster importer on disposable 64 MiB loop members. Each worker
opened the member and waited before submitting discard. The controller
killed and reaped the requester before trying a new writable import.

| Worker custody | Import while worker is held | Terminal result |
| --- | --- | --- |
| No retained import record | Admitted | No discard submitted; test ranges and backing allocation unchanged |
| Retained open import record | Refused with `MemberIoInFlight` | Admitted after worker exit; only the 64 KiB target read as zero and the backing file released 128 512-byte blocks |

The guarded worker used Linux `blkdiscard` on the loop device and synced
before sending success. It kept the import open until exit. A replacement
writer then imported and exported the same roster. Both adjacent 64 KiB
ranges retained their original bytes. All 147 default Pool import tests
also passed; the destructive fixture is opt-in.

This test uses a fixture label and a fixed disposable range. It does not
select a free range from the mounted allocator, exercise mounted discard,
kill a provider inside the kernel, or establish fencing across guest or
host loss. A real trim lane still needs an exact reservation that excludes
allocation, checkpoint staging, and replay for the life of the request.
Keep the trim worker separate from the foreground providers. Do not retry
a possibly submitted discard on behalf of a new owner.

## Run on a disposable Linux guest

Build the `tidefs-pool-import` library tests. On Linux, attach a new 64 MiB
file named `disposable-trim-member` on the guest's disposable ext4 scratch
as an unused loop device. The test overwrites its label and data. Set
`TIDEFS_TEST_TRIM_SCRATCH` to that file's containing directory and
`TIDEFS_TEST_TRIM_LOOP` to the exact `/dev/loopN` path. Run the test binary
inside a private mount and PID namespace with the exact filter
`--ignored --exact trim_custody_test::discard_import_custody --nocapture`.
Do not use a loop member attached to a live Pool or mounted filesystem.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Pinned test | `4412309da5adc3bcbd22d7eace511e21107f508a` |
| Linux kernel | `7.0.0-44-generic` |
| Linux paired run log | `fea078d6fba7d3d3918f979e46effcd2dc17067d9c381324d7ff6295247451cc` |
| Pool import suite log | `a778095a54ef09ee3b728bd7a222ad3b1a2b89325326f977ca5a1b5c8c6fff40` |
| Release test binary | `a69cbab654ddf61353b3f0d6fc9a5f3bab7c32958437df264aad339b74e0c0c0` |
