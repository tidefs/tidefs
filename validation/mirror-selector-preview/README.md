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
