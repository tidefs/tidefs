# Withholding the raw frame header does not reserve the append tail

Do not stage independent writes inside the active raw append window
using only a withheld header. The scanner follows the length of the
previous record. A replacement of a different length can move that
frontier inside staged payload bytes. Leaving the original header
invalid does not protect the new frontier.

## Linux recovery fixture

The fixture used the production Store encoder and cold scanner on fresh
file-backed raw members. It staged a later frame while leaving an
earlier gap, synced the writes, and reopened the Store read-only. The
first open stopped at the gap in all five cases. The fixture then filled
only the earlier frame and reopened again. It omitted the normal stop
header at the refill end to model the cut between writing the frame and
installing the stop. Each case kept an unrelated guard byte-exact.

| Earlier refill | Bytes at the next frontier | Cold scanner result |
| --- | --- | --- |
| Same length | No outer header | Stops before the later record |
| Same length | First 48 bytes of the outer header | Stops before the later record |
| Same length | Complete outer header | Reads the complete later record |
| Longer | Frame-shaped bytes inside the staged payload | Reads the embedded record |
| Longer | Stop at the shifted address, synced before refill | Stops before the embedded record |

The embedded record was valid for the exact next birth and current
window epoch. This is a raw Store discovery result from a constructed
on-disk state. The fixture did not select a new Pool root, issue mounted
writes, or test power loss. The precleared case protects one known next
address; it does not reserve the staged range across reopen, complete a
publication, or establish the price of clearing and syncing each stop.

## Next write-placement gate

Keep ordinary append and checkpoint staging outside any range owned by a
nonterminal worker. Test a bounded reservation recoverable from selected
geometry, not a reconstruction from the bytes found near the replay
frontier. The owner must charge both reserved data space and the complete
control publication without spending the recovery reserve. First prove
that a second ordinary write returns from a disjoint member transfer
while the first is held. Then cut before and after the selecting update,
with a refill of a different size and an actual checkpoint or retirement
turn. Recover the exact selected files and guard, and keep unselected
ranges out of both replay and reuse until authority and custody allow it.
The [two-slot mounted trial](CURRENT-TWO-BODY-WRITES.md) supplies a positive
control for physical overlap, not a reusable allocator.

| Item | Revision or value |
| --- | --- |
| Scanner fixture revision | `d0639e44c579235eceb7e24c5d74917987325410` |
| Linux kernel | `6.8.0-155-generic` |
| Focused raw scanner tests | 5 passed |
| Focused Linux log SHA-256 | `3534afa6b244034e6f2ca84662df52ae0bf862b2b989a6babecd24374770fcaf` |
| Model | [`RawHeaderLast.v`](../../../proofs/local-root/RawHeaderLast.v), 5 closed theorems |
