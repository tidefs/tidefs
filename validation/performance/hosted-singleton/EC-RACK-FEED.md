# Raw `4+2`: rack pairs and a shared feed

A healthy stripe did not establish the failure envelope. On Linux, an
ordinary Pool read reconstructed the exact object when both shard bodies in
one declared rack were unavailable. When a
shared feed affected one body in each of the three racks, the ordinary
read returned an integrity error, not payload bytes. The strict read
failed for all four damaged stripes.

## Method

The fixture used production Pool placement to write a deterministic
256 KiB + 17 byte object and a separate guard. It bound the six target
member GUIDs, shard indices, and physical frame births to the selected
receipt. The three declared racks used member pairs `[0, 1]`, `[2, 3]`,
and `[4, 5]`; the shared feed used `[1, 3, 5]`. The fault changed a byte
inside each affected shard body, not its header, label or receipt. Each
case reopened read-only. The test checked the ordinary receipt-backed
read, strict read, unaffected guard, and exact receipt and raw frontiers.
Restoring just those bytes made the original receipt pass strict read
again, without rewriting the placement.

Run `cargo test --release --offline --locked -p tidefs-local-object-store
--lib raw_erasure_checks_rack_and_shared_feed_losses -- --nocapture`.
Without an environment override the fixture uses regular raw files. For
Linux block coverage, pass six distinct disposable block devices in
configuration order as the colon-separated `TIDEFS_TEST_EC_LOSS_MEMBERS`.
The fixture **initializes and writes those devices**. The two recorded
block runs used fresh 64 MiB Linux loop members on kernel
`7.0.0-44-generic`. The regular-file arm and both related strict-read and
raw-refill tests passed as well.

| Loss case | Member slots | Run 1 shard indices | Run 2 shard indices | Ordinary result |
| --- | --- | --- | --- | --- |
| Rack 0 | 0, 1 | 2, 4 | 2, 1 | Exact |
| Rack 1 | 2, 3 | 1, 5 | 3, 0 | Exact |
| Rack 2 | 4, 5 | 0, 3 | 4, 5 | Exact |
| Shared feed | 1, 3, 5 | 4, 5, 3 | 1, 0, 5 | Integrity error |

## Decision and limits

The [failure-envelope model](../../../proofs/local-root/EcFailureEnvelope.v)
counts distinct surviving indices under the actual union of affected
members. Its rack-versus-feed case and its separation of reconstruction
from serving authority were checked in Rocq. The loop fixture exercises
both outcomes with real receipt-bound frames and checks that strict
verification stays separate. It does not simulate loss of labels,
receipt copies, network, or selected-root service, and does not qualify
import with members absent. The loop devices share a backing host. Their
rack and feed labels are inputs to the test, not claims about physical
independence. Production placement retains the device-level policy.

Keep this check off the healthy read path. A placement policy that needs
rack and feed coverage must evaluate both against the same authoritative
member assignment, rather than count racks or infer independent feeds.
Do not promise restoration until repair capacity is checked separately.
No thresholds, costs, or OpenZFS/Ceph performance comparisons were
measured here.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Tested source | `tidefs/tidefs@b2b37c31344e73568cd5372393ef044301d2face` |
| Test binary | `624a9528853fcbbd6cc820776c0c7d246dccfe461174baaea983833157f19c97` |
| Test log | `08824a9b41cf75c81ca06c07fa4200854557a5418e118aea04f796787ad0cee2` |
| Loop trace 1 | `695e7df9fb1eb725f379e15c09e21df8c0bad9a0b3211206405b60c39c4d713f` |
| Loop trace 2 | `2a9158a79ff998f5d5163d3e8938dad12bbc9872d65ab6707dfb3eba4272f7b3` |
