# Direct mirror selector preview replay

Private QA fixture for candidate `8514188a4` against control `f3c218cb6`.
The ordinary installed package, not the fixture, writes the member media.
These are Linux/KVM observations, not physical-power evidence.

The `probe` payload uses the same checked 64 MiB direct-I/O image in all
arms. Runtime interposition parks the other member before its selecting
write. It cannot reach the first selector-cut marker on the serial
control. The host checks both slots on both backing images, damages the
lagging exact prepare, verifies attach refusal with unchanged images,
restores the byte, and checks all 64 MiB after writable cold open. For
both injected-EIO arms, the successful peer finishes and rereads its
pair before the failed consumer returns. A second flush must return
`EIO`; cold recovery is checked separately.

Build `probe/consumer.c` static and `probe/stall.c` as a shared library
using `cc -O2 -Wall -Wextra -Werror`. Use `probe/run.py directions`
with the candidate's installed `tidefsctl`. Timing uses the unchanged
consumer, init and negative-injector library from the previous prepare
comparison (not the selector injector), and rotates nine arms with
`timing/run.py paired`. Retain the same `boot()` and disposable Linux
ublk/OpenZFS inputs as that comparison. Path settings describe the
session's disposable QA machine, not public prerequisites. The two
`mixed-*.patch` files reproduce the fixture-only changes against the
archived candidate; place patched `run.py` under `run-s6-qa.py` for the
recorded `mixed-check` wrapper. The standalone injector does not run
for timing or mixed probes.

## Final drain preview

Apply `final-*.patch` to a disposable copy of `probe/`. This targets the
installed `157912f65` final-drain preview against `5f3aa7b9b`. With all
four selector copies read back, the injector parks one member before
its final reclaim row, and stops at the other member's readback or
injects a final `fsync` error. The host checks both selector pairs and, in
each cut, the one-sided exact replacement receipt. The next boot checks
the entire live image and the retained snapshot via offline rollback.
Build `probe/consumer.c` statically for the minimal initramfs. The first
post-attach publication warms the ordinary overwrite path without the
injector armed. A trace showed that the cold first publication after
creating the retained snapshot uses the serial general path; a parked
member cannot be used to test the joined helper there.

## Single final handoff barrier

After `final-*.patch`, apply `one-final-barrier-*.patch` to the same
copy of `probe/`. This targets the serial preview `19757fcdc` against
`2e8efd834`. Only the full `fsync` may cover the final attached row;
the injector refuses a separate `fdatasync` at that boundary. One cut
stops before the first full barrier, the other after its exact attachment
readback. Fault A must not complete either readback; fault B must follow
successful A readback. The failed flush and retry must return `EIO` and
no arm may lose the exact live image or retained snapshot.

For the single strict-prepare barrier variant, apply the four
`one-prepare-barrier-*.patch` files after the final-drain variants above.
The observer separates the combined root prefix from its receiptless
row. It refuses a separate `fdatasync` or any selector write before the
cut. It cuts before the first member's strict full sync and after both
full syncs and their row and prefix reads. Fault arms fail each member's
strict sync separately and check the caller sees a fenced retry. Reboot
and compare the complete primed volume, then roll back its retained
snapshot and compare every byte again.
