# What the owner syncs for a dirty FUSE `fsync`

In the sampled raw singleton workload, **all 159–179 owner member syncs
per four-client run belonged to the dirty `fsync` path**. The Linux owner
did not issue any of these calls directly from OPEN, WRITE, FLUSH,
RELEASE or a background callback. The separate host write provider did
issue syncs for the detached path. A clean `FLUSH` reduces close stalls,
not the member work needed to select and acknowledge a dirty commit.

## Call sites

Each row wrote sixteen precreated files on the same single raw file
member over ext4: ordinary open, 64 KiB write, full file `fsync` and
close. The final directory sync and read-only reopen are outside the
analysis window. All four disposable rows verified the full 1 MiB
payload twice after reopen. The two four-client rows with nine
selections had the same call counts with clean `FLUSH` on and off.

| Clients | Clean `FLUSH` | Selections | Owner prepare | Owner commit tail | Owner final sync | Owner total | Provider total |
| ---: | :---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 4 | On | 9 | 99 | 35 | 45 | 179 | 50 |
| 4 | Off | 9 | 99 | 35 | 45 | 179 | 50 |
| 4 | On | 8 | 88 | 31 | 40 | 159 | 48 |
| 1 | On | 16 | 176 | 63 | 80 | 319 | 64 |

* **Before posting the selector** (`prepare_inode_sync`): 11 owner
  calls per selection. This includes metadata and dependency batches,
  native checkpoint preparation, placement receipt/authority sync,
  reclaim and the full Store sync used to seal dependencies. Moving
  the selector I/O off the owner did not move this preparation.
* **After selector success** (`finish_commit_tail`): four calls per
  selection, except one fewer reclaim append per run. This sample
  went through a Pool object put, its placement receipt and strict
  authority storage. Keep the distinction between the commit tail
  and the selector itself.
* **Before completing the file `fsync` reply** (`finish_inode_sync`):
  five calls per selection. The final `Pool::sync_all` is not just
  a single syscall: member syncs here include Store reclaim, committed
  root and space-accounting writes as well as barriers on the member.
* **Host write provider**: two `fdatasync` calls per selector via
  `raw_receipt_selection::write_copy`, plus 32 at one other provider
  call site per row. The count from the owner excludes all provider calls.

The owner was inside these member syscalls for 43–47% of the four-client
application window by interval union. This is elapsed time, not CPU
or exclusive disk time. It can include guest scheduling delays; guest
steal during the timed window was about 35%. The per-selection count is
an observation for these runs, not an invariant for other workloads.
These are instrumented diagnostic rows, not new OpenZFS acceptance rows.

## What to change next

Retain the [one durable commit chain](../../../docs/design/foreground-storage-redesign.md)
contract. First establish which work before selector issue is required
for the exact dependency frontier, and which post-selection objects
replay must be able to rebuild or must see before `fsync` succeeds.
A real test must hold the prepare barrier while a disjoint ordinary
request progresses, then cut before selection, after each selector
copy and before the final sync reply. On read-only reopen verify bytes,
allocation/reclaim state and the exact selected generation, and check
that an uncertain write still fences the owner. Measure the same
acknowledgement floor and charge any work deferred until checkpoint or
export. The stack count alone licenses neither skipping a barrier nor
moving a blocking wait under the dispatcher or owner guard.

## Reproduction

Run `compare.py ... selector 4 --routing --phase-trace <new-directory>
--sync-stacks` on disposable media in the same private `/run/tidefs`
namespace as [the clean close bracket](CLEAN-FLUSH.md). Add `--clean-flush`
for the opted-in private runtime. Run `summarize_sync_stacks.py
<owner-ELF> <provider-ELF> <row-directory> ...` on Linux using the exact
ELFs. The shim records only PCs in the main executable's executable
segments, relative to its ELF load bias, and emits a sidecar only when
requested. The decoder requires a one-to-one join of successful member
sync events and sidecar entries on kind and monotonic begin/end. It
symbols the observed return PCs; optimized-out frames can be absent.
No runtime code, mount policy, persistence or operator media changed.

| Pinned evidence | Revision or SHA-256 |
| --- | --- |
| Private runtime source | `041e0c5e4d0da5bc472f604540bcb085f3a62fa8` |
| Recording fixture | `3ec64faff1c744d84957073c5d580c6b104be378` |
| Stack decoder source | `c26b5a74e501a045267a6edf9c5d285b5ae502fc` |
| CLI | `eae05464f94745824e898bb0ab72585b0afe8a0868216143464ebf5151e9bbd9` |
| Host provider | `aa18372d7502d860bdffd09dd13acbe86ef0727d7199e848e1ce32f9c97b93dc` |
| Four resolved stack summaries | `4ebe4952513398a35d2e815f08d0062415d3b8991f08cccb595d81b480804a0b` |
| Retained log manifest | `83bb0a200d2e99f9d4718e1aa8102f44db30320f61edea29b5989c2de7ddf313` |
