# An exact older choice can survive a torn `4+2` successor

In two Linux loop runs, a four-member read-only Pool recovered the exact
predecessor receipt from its member selectors while the full six-member
roster recovered the successor. The four-member view still found the
exact successor prepare. Verifying all three selector slots on the
member with the injected tear detected the mismatch. The current
partial-roster canonical read refused.

## Method

The fixture first selected the predecessor on six raw `4+2` members.
It staged, sealed, and checked a different successor on all six, with
no selector changes. Then it used real Store activation to obtain exact
successor selector bytes on member 2 and to select the successor on
member 0. With the writer dropped, it installed the media image of a
torn first normal selector write on member 2: one exact predecessor
normal copy, one invalid successor normal copy, and one exact successor
witness. Member 0 retained all three exact successor slots. The test
injected the slot image explicitly; it did not power-cut the guest or
measure natural tear behavior or write ordering.

| State | Full-roster canonical read | Members 2–5 | All three slots on member 2 |
| --- | --- | --- | --- |
| Predecessor selected; successor prepared | Exact predecessor | Exact predecessor choices and successor prepares; canonical read refused | Verified |
| Member 0 selected successor; member 2 has injected tear | Exact successor; convergence pending | Same reported choices, prepares, and append frontiers; canonical read refused | Refused |

Both subset canonical reads failed with `strict read could not resolve every
receipt target`. Read-only recovery left the injected selector image intact.
Each trace showed two fault-injection writes and one data barrier, all
on member 2, and no member writes or barriers in the two marked
observation intervals. The raw-file control and five focused neighboring
tests also passed. Rocq rechecked `EcInterruptedDecision.v`.

To reproduce, run:

```sh
cargo test --release --offline --locked -p tidefs-local-object-store --lib \
  raw_erasure_survivors_report_old_choice_beside_torn_successor -- --nocapture
```

The fixture uses raw regular files by default. To run it on block devices,
pass six distinct disposable device paths in the colon-separated
`TIDEFS_TEST_EC_TORN_CHOICE_MEMBERS` variable. **The fixture initializes and
writes those devices.** Both traced runs used fresh 64 MiB Linux loop
members on `7.0.0-44-generic`. Omitted members remained attached but were
not supplied to the four-member open.

## Decision

Do not treat a recovered local choice as proof that no newer attempt
exists. Exact slot verification distinguishes the injected tear here,
but cannot reveal an activation that is entirely on an omitted member,
as the [hidden-choice fixture](EC-HIDDEN-CHOICE.md) shows. A proposed
partial-roster importer would need both exact current-attempt evidence
and a recovery rule for unknown evidence. Neither test establishes that
append retention preserves such evidence through reuse. Keep the current
refusal; no production selector, import, or acknowledgment behavior changed.

| Evidence | Revision or SHA-256 |
| --- | --- |
| Tested source | `tidefs/tidefs@2bd16f8d3de72da9bc975a01020f6db0474f815a` |
| Test binary | `c765a32ba8f63cd964403decbd598c13a7cb1ce1e9772fc4acfb5b610669a1e1` |
| Test log | `68b9528aeb3660365d324b0f256d4a5b59b344fd727a3763b2988fdc980df85e` |
| Loop trace 1 | `98a55fbea64f2ac0bc70760d71650c1a5e83c7cff42840831c1a98c755279260` |
| Loop trace 2 | `07439d63557b3b21ddbedee558552edd97ada9c026071453c99e79f2bbbc04e7` |
