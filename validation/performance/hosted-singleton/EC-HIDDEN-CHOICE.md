# A missing member can hide the first `4+2` canonical choice

Four surviving members exposed the same predecessor choice and exact
successor prepare at two publication cuts. The complete roster returned
the predecessor at the first cut and the successor at the second. An
import that sees only those four members cannot use their prepare
records to distinguish the cuts. The current importer refused both.

## Linux carrier

The fixture wrote a selected predecessor to a six-member raw `4+2` Pool.
It used the Pool planner and erasure encoder for a different successor,
then staged the exact receipt on each member with the Store. It synced
all members and checked every prepared target. The test stopped before
selector activation for the first observation. For the second, it called
the existing Store activation on member 0, then dropped the writer
without selecting on the rest of the roster. Every observation opened a
fresh read-only Pool. The subset omitted members 0 and 1 from its device
list; all files or block devices remained attached to the guest.

| Publication cut | Complete-roster canonical read | Observation on members 2–5 |
| --- | --- | --- |
| All six prepares sealed, no activation | Exact predecessor; no pending convergence | Predecessor selected; exact successor prepare exists; open refuses |
| Only member 0 has activated | Exact successor; remaining selection pending | Same selected receipt, parent evidence, prepared birth and frontier; open refuses |

Both subset cases returned `strict read could not resolve every receipt target`.
The two loop traces showed three selector writes and two data barriers,
all on member 0, between the observations. They showed no member writes
or barriers during either marked observation. This is a cut at the Store
selector and canonical read boundary: the test payloads need not decode
as a Runtime catalog, no publication was acknowledged, and no power loss
or degraded filesystem mount was tested.

Run `cargo test --release --offline --locked -p tidefs-local-object-store
--lib raw_erasure_survivors_cannot_distinguish_hidden_first_choice -- --nocapture`.
The fixture uses raw regular files by default. To run it on block devices,
pass six distinct disposable device paths in the colon-separated
`TIDEFS_TEST_EC_CHOICE_MEMBERS` variable. **The fixture initializes and
writes those devices.** Both recorded loop runs used fresh 64 MiB Linux
loop members on `7.0.0-44-generic`. The regular-file arm and four focused
controls passed too.

## Design consequence

[`EcColdDecision.v`](../../../proofs/local-root/EcColdDecision.v) checks
that identical survivor observations cannot produce both decisions of
the complete-roster model. It also checks a lower bound: if any two
members can be omitted, at least three distinct healthy copies of a
completed decision witness are needed to guarantee that one copy is
present. This is an availability bound for a witness already committed
and verified, not a selection or acknowledgment protocol. Three copies
alone say nothing about a partial witness write, stale evidence, or
conflicting choices.

Preserve strict import. A future design must bind any proof to the exact
Pool, roster, predecessor and successor, and define both the publication
cut and refusal at interrupted witness writes. No surviving prepare,
numerically newest receipt, or absence of a witness may stand in for the
missing decision. Do not add a healthy-path barrier before showing how
the decision fits the existing publication boundary. This fixture does
not compare performance or qualify degraded import.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Tested source | `tidefs/tidefs@af3a7ab1bbc68d2d5f813c45273d19d071d0e777` |
| Test binary | `d0edf1345b5043c406a715f0a8c276ae9ba36e29927fd8852125a17ba1c95070` |
| Test log | `7106bc74cc8f42bb8bd8666fabd66fe50cdf094e4cb98099ad7bc6ccea3cfb5e` |
| Loop trace 1 | `74abed3fba30d549e884fd3cbd8cdf8dc76770e91ac2792278bf1cd322fb7ad7` |
| Loop trace 2 | `258f238a2b3842049e992ce889b0800f098ad0439a022f12f2d1c6f73894fe06` |
