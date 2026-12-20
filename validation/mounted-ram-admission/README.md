# Host RAM reservation for mounted read caches

An ordinary Linux FUSE Pool owner, a rebuild-only mount, or a read-only
snapshot export can reserve one 40 MiB envelope from the host policy:
32 MiB for file and window copies and their retained index and eviction
queue, and 8 MiB for inode ARC records, their resident tables and eviction
history, and daemon attribute and name replies. The respective per-dataset
limits are 16 MiB and 4 MiB. The
`mounted_read_cache` retained byte totals include both payload and allocated
tables. A table stays charged while it holds any entry, even when most of
its slots are empty. The cache frees the tables when the last entry leaves.
Attribute replies charge their allocated table to the inode allowance,
including empty slots. Removing a reply returns no credit until its table
shrinks or is freed. Positive name replies charge both name copies, the
allocated lookup table, and the least-recently-used queue. Negative
replies charge the retained names and the backing vector. Both caches
keep empty slots charged until the backing is freed.
Denied inode admission skips daemon retention without changing the reply
or its kernel TTL. A zero attribute TTL also skips attribute retention.
A lookup discards its expired attribute reply, and later fills prune
expired attribute entries.
Managed Linux `block attach-reader` attachments use the same policy. An
attachment reserves one 128 KiB subdivision for retained verified payloads
and the cache entry table, not a whole slot. A slot can hold a FUSE Pool
or up to 320 peer readers, never both. On one host, at most one attachment
can reserve a peer cache for a given Pool and dataset. A peer cache holds at
most 32 frames; long fragments may reach the byte limit sooner. The byte
limit also applies when no host policy is configured.

The host limit is the number of slots times 40 MiB, even when a reservation
is only partly used. It does not bound process RSS, allocator overhead,
the kernel page cache, dirty data, transient I/O buffers, kernel lookup
references, or the live namespace.

Before starting participating mounts and attachments, run
`tidefsctl pool cache-ram-slots COUNT --initialize` as root on Linux.
The command creates `/run/tidefs/cache-ram` with all 32 slot files and
sets the enabled count (`0..=32`). It refuses to replace an existing
policy. It also refuses while a participating mount or managed reader
retains data without a policy. Stop older binaries first, since they may
not hold this guard. Recreate the policy after reboot if `/run` is volatile.

All participants must see the same policy and slot inodes. Managed
readers need write access to the slot files for Linux range locks; they
do not write to the files. If provisioning by hand, stop participating
carriers first. Keep the parent, directory and files root-owned and not
writable by group or others. Do not use symlinks or hard links.

To change only the count, run `tidefsctl pool cache-ram-slots COUNT` as
root. If you provisioned the policy by hand, the requested slot files
must already exist. The command refuses while a carrier holds a reservation,
and it does not replace slot files. It atomically publishes the count,
keeping the limit file's group and permissions. If the file has extended
attributes, including an access ACL, it refuses rather than dropping them.
`0` disables retention for new attachments without removing the policy.
Already bypassed mounts and readers do not change their budgets in place.

Managed readers take the dataset lock on `slot-0`, outside its payload
cell range. Replacing just the `limit` inode with the same count no longer
splits that lock. This does not support live roster changes. Stop older
managed readers that still lock `limit` before starting readers that lock
`slot-0`; the two versions do not share the dataset lock.

Keep `/run/tidefs`, `cache-ram`, `limit`, and every slot on the same mount as
`/run`. A separately mounted directory or entry, including a bind mount
from the same filesystem, disables retention for a new attachment.
Admission also bypasses retention if the kernel cannot check the mount
boundary. Participants must share the same `/run` mount and policy inodes;
this check does not coordinate independent mount namespaces.

`pool status --json` reports `mounted_cache_host_admission` as `reserved`,
`bypassed`, or `not_configured`. Valid but full, zero, or broken policy means
no retention for that mount; reads return authoritative data as before. If
the policy lookup confirms it is absent, existing owner-local limits apply.
A bypassed owner does not retake an available slot until remounted.
Managed readers log admission and use the same zero-retention path when
denied. A hash collision between different dataset identities can also
deny retention; it cannot let a second attachment bypass the dataset cap.
An explicitly zero-frame reader does not reserve anything. Neither
admission nor local reservation release changes quorum, grant return, or
frame validation.
Nonparticipating mount namespaces, older versions, clustered FUSE,
native mounts, and other block paths
are outside this policy. It is not a cluster-wide limit.

## Check repeated buffered EOF tails

In a disposable Linux FUSE guest with 4 KiB pages and a fresh private
`/run`, run `eof-tail.py BEFORE AFTER SCRATCH` with the two `tidefsctl`
binaries and an existing scratch directory outside `/run`. Pass
`--control-only` to run a single baseline batch without mutations.

The test drops the kernel page before each request. The first request
must not fill the cache. After the second, Pool and dataset status show
the 733-byte tail charged as a window. A sparse extension beyond the
cached page must remove it. Truncate and reimport must return exact bytes.

On Linux 6.8.0-147, four batches per build on the same file-backed Pool
turned 1,024 owner misses on `tidefs/tidefs@abad9fe2b` into 1,024 owner
hits with the patch. The median of batch medians fell from 141 to 75 µs.
The median of batch p95s fell from 188 to 95 µs. This measures repeated
buffered tail reads on that Pool, not sequential throughput or a
comparison with another filesystem.

## Check a buffered page and tail together

Run `eof-tail.py BEFORE AFTER SCRATCH --paired` in the same private
Linux FUSE guest. The fixture alternates a full page and the adjacent
733-byte tail, dropping each kernel page before reading. It checks both
fill orders, the Pool and dataset charges, and exact replies after
sparse extension, truncate, and reimport.

Two runs on Linux 6.8.0-147 each alternated the baseline
`tidefs/tidefs@972edd145` and the candidate on the same Pool. There were
4,096 measured reads per build after warmup. The baseline hit for
all 2,048 full pages and missed for all 2,048 tails. The candidate hit
for all 4,096 reads. Across batches, the median tail read fell from
235 to 111 µs and the median tail p95 from 374 to 179 µs. Full-page
latency varied by run. These figures apply to this paired workload.

Run `eof-tail.py BEFORE AFTER SCRATCH --adjacent-refill` to test a
previously cached pair with a gap. The fixture fills the last full page
before the tail, then checks the next tail read. Use `--reverse` to
reverse build order. The same fixture tests a nonadjacent replacement
and verifies the file after sparse growth advances EOF.

In two runs on Linux `7.0.0-44-generic`, the candidate replaced the
full page without increasing the charge and hit on all 16 next-tail
reads. The baseline missed and refilled all 16 tails. The 16
nonadjacent probes per build missed and refilled in both builds.
Both sparse extensions invalidated the old tail, and all 18 file checks
after read-only reimport returned exact bytes. This measures cache hits
and charge, not latency or device I/O.

## Check an overlapping refill at the edge of two cached windows

In the same private Linux FUSE setup, run:

```sh
python3 -B validation/mounted-ram-admission/overlap-pair.py BEFORE SCRATCH --after AFTER
```

Repeat with `--reverse`. The fixture warms two adjacent
8 KiB windows, reads the preferred window once, and refills across its
outer edge. It checks the next read's bytes and owner counters, plus the
Pool charge. Repeat in both directions and with a gap between the old
windows. After each comparison, overwrite across a page boundary,
truncate into the shifted span, and check exact bytes on read-only
reimport.

In two Linux `7.0.0-44-generic` runs, all 16 preferred-window revisits
hit with the change. The prior build missed all 16 and refilled 128 KiB
in total on those revisits. The change kept the 16 KiB pair within its
existing charge; the prior build released 8 KiB at each edge refill.
All 16 gapped-pair revisits per build missed. Both overwrite and truncate
checks passed, and all 16 files matched after read-only reimport. These
are owner-cache counts, not latency or device I/O measurements.

### Compare the same refill under dataset pressure

Run the pressure fixture with the pre-shift, shift, and reclaim builds.
Repeat with `--reverse` to reverse the build and entrant order.

```sh
python3 -B validation/mounted-ram-admission/overlap-pressure.py BEFORE SHIFT SCRATCH --reclaim RECLAIM
```

The fixture starts each trial with 127 cached 128 KiB files and the
adjacent 16 KiB pair under a 16 MiB dataset limit. The initial charge is
16,674,064 bytes, including tables. After the edge refill, read a new
whole file, revisit the oldest resident file, revisit the preferred
window, then read the new file again. The fixture checks bytes and samples
the mounted owner's counters after each read.

| New file | Misses (before / shift / reclaim) | Refill KiB | Whole-file evictions | Reclaimed KiB |
|---:|---:|---:|---:|---:|
| 96 KiB | 4 / 3 / 3 | 112 / 104 / 104 | 0 / 0 / 0 | 0 |
| 100 KiB | 4 / 4 / 3 | 116 / 236 / 108 | 0 / 2 / 0 | 4 |
| 104 KiB | 4 / 4 / 3 | 120 / 240 / 112 | 0 / 2 / 0 | 8 |
| 112 KiB | 5 / 4 / 4 | 256 / 248 / 248 | 2 / 2 / 2 | 0 |

Each row repeated four times per build, split between the two edge
directions, on Linux `7.0.0-44-generic`. The before build is
`tidefs/tidefs@cf3d06cf02`. The shift build adds the read-cache change
shipped in `tidefs/tidefs@e0de111761`. The reclaim build adds the trim
to the same source. All 1,584 file checks matched after read-only
reimport.

The shift build displaced a 128 KiB file at the middle two sizes;
revisiting it displaced another. Reclaim avoided those evictions. A
separate final read checks the tradeoff: the incoming edge still hit
after the 4 KiB trim, but missed after the 8 KiB trim. The preferred
range hit after either trim. These counts describe the owner cache,
not latency or physical I/O.

### Repeat mixed reads without remounting

Run the same three builds on a mixed stream. Repeat with `--reverse`
to reverse the build order without changing the order of the reads.

```sh
python3 -B validation/mounted-ram-admission/overlap-mixed.py BEFORE SHIFT SCRATCH --reclaim RECLAIM
```

Each build starts with 127 cached 128 KiB files under the 16 MiB
dataset limit. It runs two passes of 24 turns on the same mount.
Each turn reads two windows and an overlapping edge, a 96–112 KiB
whole file, and two files from the original warm set. One third of
the window pairs start with a gap. Revisit both ranges and the
arriving file four turns later. Cache-only Pool status separates
refill bytes from misses and verifies the charge after each group
of reads. The fixture checks the bytes of every read and compares
the entire file set again after read-only reimport.

Each build served the same 612 measured reads per run on Linux
`7.0.0-44-generic`. The two build orders produced identical counts at
every step. All 1,050 file checks matched after read-only reimport.
The table reports owner-cache counts, not elapsed times or device reads.

| Build | Hits | Misses | Whole-file refill KiB | Window refill KiB | Total refill KiB | Evictions | Refused fills |
|---|---:|---:|---:|---:|---:|---:|---:|
| Before | 244 | 368 | 5,416 | 1,128 | 6,544 | 43 | 3 |
| Shift | 258 | 354 | 5,544 | 1,104 | 6,648 | 45 | 6 |
| Reclaim | 261 | 351 | 5,416 | 1,072 | 6,488 | 44 | 9 |

Reclaim trimmed three times, returning 16 KiB in total. Compared with
shift alone, it cut refills by 160 KiB, gained two preferred-window
revisit hits on adjacent pairs (16 to 18 of 30), and lost two incoming-edge
revisit hits on those pairs (29 to 27 of 30). Gapped preferred-window
revisits missed in all three builds, and all 44 arriving whole-file
revisits hit in each build. Compared with the pre-shift baseline, reclaim
cut refills by just 56 KiB while adding one eviction and six fill
refusals.

### Count the request bytes of read-cache misses

Run the [miss request bytes check](miss-request-bytes.py) in a private
runtime on Linux FUSE:

```sh
python3 -B validation/mounted-ram-admission/miss-request-bytes.py TIDEFSCTL SCRATCH
```

On Linux `7.0.0-44-generic`, a 128 KiB root miss and an 8 KiB child miss
added two misses and 139,264 requested bytes. The warm root reread
added 131,072 served hit bytes and zero miss bytes. Child unmount kept
the Pool total and moved 8,192 bytes into `retired_activity`. A 64 KiB
miss on a second admitted Pool did not change the first Pool's counters.
The full and cache-only JSON reports agreed with the activity-only
report, and the text report showed the same total. Read-only reimport
reset the counters and returned both files byte-for-byte. The stock
build (`tidefs/tidefs@9ad6aa0168`, tested with `--legacy`) omitted the
field without changing the existing hit or miss counts.

### Count payload bytes on whole-file scan bypasses

In a private Linux FUSE runtime, run the [scan-bypass bytes check](scan-bypass-bytes.py):

```sh
python3 -B validation/mounted-ram-admission/scan-bypass-bytes.py TIDEFSCTL SCRATCH
```

The fixture warms a root and a child dataset to just below each dataset
limit. The root bypasses a 128 KiB fill and a 4 KiB fill (135,168 bytes).
The child bypasses two 4 KiB fills (8,192 bytes). Check that neither scan
changes cache residency and that the Pool reports 143,360 bypassed fill
bytes in full text and in full, cache-only, and activity-only JSON.
Unmount the child and check that its 8,192 bytes move to `retired_activity`
without changing the Pool total. A second admitted Pool stays independent.
Read-only reimport resets the counters and verifies the file contents.

Use `--legacy` with a build that has `miss_requested_bytes` but lacks the
new field. On Linux `7.0.0-44-generic`, both build orders and both scan
orders gave the same existing event counters and residency. All 3,092
mounted reads and 1,040 checks after read-only reimport matched the
fixture bytes. This checks accounting, not throughput, latency, or bytes
read from storage.

### Check short reuse at the small-file slot limit

Run the [short slot turn](short-slot-turn.py) on a private Linux FUSE
mount with a tmpfs member. Repeat with `--reverse` to reverse the case
order and start with shuffled rather than linear reads.

```sh
python3 -B validation/mounted-ram-admission/short-slot-turn.py TIDEFSCTL SCRATCH
```

To compare two builds, pass `--compare-cli TRIAL_TIDEFSCTL`. Each pair
uses the same seeded member and fresh imports. The build order alternates
between the linear and shuffled trials. Use `--reverse` to swap which
build goes first for each read order.

Fill the 256 base slots with 4 KiB files, then reread the same 224 files
twice; leave the last 32 cold. After each of four bursts, reread the 224
hot files. The repeat and walk cases have the same first burst and hot
return. The next bursts either repeat the first 48 files or read 48
different files each time. The replay-once control matches the repeat
case through the first two bursts and hot returns, then reads two new
sets. The fit control always reads the original 32; the switch-fit
control alternates the original 32 and 32 other files.
Check exact bytes and take cache counter and residency samples between
bursts and hot returns. Check all 448 files after read-only reimport.

On Linux `7.0.0-44-generic`, the stock owner missed and bypassed all 48
fills in each repeat and walk burst, in both read orders. The fit control
had zero misses; the switch-fit control missed 32, 0, 32, and 0 times.
All 224 hot files hit after each burst. Cache residency stayed at 256
files and 1,071,632 charged bytes, including tables, out of the 16 MiB
dataset limit. There were no fills, evictions, slot expansions, or
sibling grants after priming. All 28,160 mounted reads and 896 checks
after read-only reimport were byte-exact. The fixture measures admission,
not latency or storage I/O.

The repeated files never got as far as replacing a resident file. The
mixed scan guard recognizes immediate repeats, but these bursts revisit
files only after other requests. Preserve the first-burst and one-pass
results in any trial; compare the later repeat bursts, hot-file hits,
charged bytes, and the switch-fit control before changing the default.

#### Try retaining a file after two bypasses

A private build used the mixed slot guard's bounded history to record
two earlier bypasses for the same inode, generation, and fill width. On
the third attempt, it could add one slot for a complete copy no larger
than 4 KiB, up to 320 resident slots. It charged the payload and table
growth to the local dataset before insertion, without evicting a file or
borrowing from a sibling. The normal scan allowance still applied.

In linear and shuffled reads, the repeat case still missed 48 times on
each of the first three bursts. The trial filled all 48 on
the third burst and had no misses on the fourth, versus 48 for stock.
It retained 304 files at 1,268,752 charged bytes: 196,608 extra payload
bytes and 512 extra table bytes. All 224 anchor files hit on each return.
The one-pass, replay-once, fit, and switch-fit controls matched stock
at every cache sample. The 40 measured mounts gave 70,656 byte-exact
reads and 896 byte-exact checks after read-only reimport.

In the original short-repeat and wider-arrival trials, `--reverse`
changed which read order ran first but left the same first build for
that read order. The results above do not test swapping builds within a
read order. The corrected runners swap builds within each read order.

The runtime policy stays unchanged. These mounts had about 15 MiB of
unused dataset budget before the trial. They do not show what happens
when a later, larger fill needs those bytes, or whether the extra history
pays for itself in latency or backing reads.

#### Introduce wider files after the short repeat

Run the [competing-arrival fixture](short-slot-compete.py) with the same
stock and trial builds:

```sh
python3 -B validation/mounted-ram-admission/short-slot-compete.py STOCK TRIAL SCRATCH
```

The fixture keeps 256 initial files and 224 hot anchors. It replaces 118,
122, or 123 of the 4 KiB anchors with complete 128 KiB copies to vary
the free bytes without changing the slot count. After four short-file
bursts, it reads each of three new 128 KiB files three times and checks
that the third read hits. It then returns twice to the anchors and the
wide arrivals, and once to the short set. Pass `--reverse` to repeat
with the opposite starting build for each read order. The counters
report bytes requested on cache misses, not storage I/O.

| Free bytes before the short burst | Short-file misses on burst 4, stock → trial | Extra 128 KiB misses on the two arrival returns | Change in total requested miss bytes after priming |
| ---: | ---: | ---: | ---: |
| 722,416 | 48 → 0 | 0 | −262,144 |
| 214,512 | 48 → 0 | 2 | +196,608 |
| 87,536 | 48 → 27 | 2 | +307,200 |

In both tighter layouts, the trial evicted more bytes to admit the first
wide file. Both builds had the same anchor miss counts on the two return
passes for a given layout and read order, but the trial missed one wide
arrival on each pass where stock hit all three. By the last short-file
pass, neither build retained the short set in those layouts. The roomy
control had no anchor or arrival return misses in either build and the
trial still hit all 48 short files at the end.

Repeating with shuffled reads first reproduced every sampled cache
counter and residency value. All 55,272 reads on 24 measured Linux FUSE
mounts and 624 checks after read-only reimport were byte-exact.

Keep the stock policy. Paying for the extra slots without evicting an
entry at insertion did not protect the later wide arrivals.

#### Test a fixed reserve for wider arrivals

A private trial held back 392 KiB (three 128 KiB copies plus 8 KiB) after
charging each extra short file and any table growth. The gate did not
reserve memory from the Pool or change how ordinary fills paid for space.
To compare that trial with stock in both build orders for each read order,
including a six-arrival continuation in the roomy layout, run:

```sh
python3 -B validation/mounted-ram-admission/short-slot-compete.py STOCK TRIAL SCRATCH --extend-roomy --both-build-orders
```

The trial left 525,296 free bytes after admitting all 48 short files in
the roomy layout and declined all extra short fills in the two tighter
layouts. With three wide arrivals, the tighter layouts matched stock on
every sampled cache counter and residency value. The roomy layout saved
256 KiB of requested misses after priming, with no anchor or wide-file
return misses.

With six arrivals, the trial evicted 112 KiB rather than 4 KiB to admit
the fifth file and 128 KiB rather than 44 KiB to admit the sixth. Both
builds still hit every anchor and wide arrival on both return passes.
The last short-file pass missed all 48 on stock and 45 to 48 in the
trial. The trial saved 64 to 76 KiB of requested misses after priming,
so the longer burst reduced the benefit rather than reversing it.

Both pair orders reproduced every sampled cache counter and residency
value within each read order. All 73,816 reads on 32 Linux FUSE mounts
and all 315 checks after read-only reimport were byte-exact. No windows
or sibling grants entered the comparison. The trial passed 146 focused
Rust cache tests. These measurements do not show storage I/O or latency.

Keep the stock policy. A fixed byte floor does not preserve the later
replacement path. It also does not preserve scan history: the trial's
fourth-burst hits left enough allowance to bypass the first wide arrival
once in the roomy layout, where stock filled it on the first read.

#### Keep short-repeat copies apart from the eviction queue

A private trial saved 48 fourth-pass misses (192 KiB requested) in the
roomy layout and 20 (80 KiB requested) in the tight layout. It kept the
extra 4 KiB copies outside the ordinary eviction queue, paid 194 KiB
and 82 KiB respectively including the index, and spent the same mixed
scan allowance on each extra hit as stock spent on a bypass. The trial
released the full extra charge before admitting the first 128 KiB
arrival. All sampled wide-file fills, evictions, return reads and
residency then matched stock.

The paired run used `short-slot-compete.py STOCK TRIAL SCRATCH --layouts
roomy tight` on Linux `7.0.0-44-generic`. Each read order ran once per
layout, with stock first for linear and trial first for shuffled. All
18,424 reads on eight FUSE mounts and 312 checks after read-only
reimport matched. This measured requested miss bytes, not storage I/O
or latency.

Do not ship the trial. A separate mounted overwrite check showed that
the bounded write publication path left all 48 provisional copies
charged after `fsync`; the following ordinary miss and fill released
them instead. All 7,176 reads and 312 checks after read-only reimport
matched in that check, so it exposed a missing invalidation rather than
a stale reply. Any successor must retire or refresh copies at write
publication, not just at explicit invalidation. It must also let a
sibling reclaim the extra charge before an ordinary admission fails at
the shared budget, without aging or evicting ordinary entries. The
single-mount comparison does not establish that property.

### Count misses after a cold copy returns

Keep the existing second-window refusal at the dataset byte limit.
An experimental exchange saved six window misses but increased total
owner-cache misses from 22 to 145 in both build orders.

On Linux `7.0.0-44-generic`, we paired the stock release build
(`tidefs/tidefs@9ad6aa0168`) with the same build plus the exchange. At
3,824 bytes of local headroom, the trial could keep a second 8 KiB
body window by replacing one 8 KiB complete copy at the clock head.
The head had to be unreferenced. The exchange kept the 16,773,392-byte
charge and used no sibling credit. First reads of new windows did not
fill. A warm 8 KiB head and a cold 4 KiB head both kept the stock
behavior.

| Phase in the cold 8 KiB case | Stock misses | Trial misses |
| --- | ---: | ---: |
| Read both windows twice | 4 | 4 |
| Alternate between the windows | 4 | 0 |
| Read 12 new windows once | 12 | 12 |
| Reread the evicted file and the rest of the original set in clock order | 0 | 129 |
| Alternate between the windows again | 2 | 0 |
| Total | 22 | 145 |

The returning file's refill displaced the first larger copy; reading
the remaining 128 files in order continued the chain. The trial
filled 16,769,024 bytes instead of 8,192, including the initial window
fill. These are owner-cache fill bytes, not physical read bytes. The
one-pass windows filled nothing in either build. All 1,884 reads after
warmup and 266 file checks after read-only reimport matched. No runtime
change shipped.

| Evidence | SHA-256 |
| --- | --- |
| Stock build | `99f49e3e253841510882ff2c7fe0c8577e252066953d7dff2d371bc16beaa4b7` |
| Trial build | `6e67ce479dabaa03a760fac11450d78b5aa8cbb8b034863e7cc45380030cc4a0` |
| Forward run | `88cddf120bf2fb4006f72ff72b0e8fbab4fae2acc141aafbd8dd8b13d84b5b29` |
| Reverse run | `93176e7169a46945f62fc693479b5127ad07279b99ed1f4a0475c33fb5b549b0` |

#### Vary the return order and read the set twice

Run the [return-order fixture](window-return-order.py) in the same
private runtime, with the frozen stock and trial binaries above:

```sh
python3 -B validation/mounted-ram-admission/window-return-order.py STOCK TRIAL SCRATCH
python3 -B validation/mounted-ram-admission/window-return-order.py STOCK TRIAL SCRATCH --reverse
```

The fixture keeps each build on the same live mount through two
passes over the returning files. It rereads both windows after each
pass. `--reverse` changes the order of the mounts, not the read
sequence within each case. The stock build had zero whole-file misses
on both return passes in all five cases, with 24 total misses and
8,192 fill bytes per mount.

| Trial order | Whole-file misses, first / second pass | Total misses | Owner-cache fill bytes |
| --- | ---: | ---: | ---: |
| Evicted file first, then clock order | 129 / 129 | 274 | 33,521,664 |
| Evicted file first, then reverse clock order | 2 / 3 | 21 | 425,984 |
| Evicted file first, then shuffle with seed 19 | 4 / 10 | 30 | 1,605,632 |
| Evicted file first, then shuffle with seed 71 | 5 / 12 | 33 | 1,998,848 |
| Clock order, evicted file last | 1 / 129 | 146 | 16,777,216 |

In each case, the first refill of the returning 8 KiB file evicted a
128 KiB copy. Reading the evicted file last delayed the cascade by one
pass. Only reverse clock order saved total misses, and even there the
trial filled 52 times as many bytes. Count at least two passes and
report both misses and fill bytes when testing mixed-width admission.
This RAM-backed mount comparison does not measure disk traffic or
establish a latency ranking.

All counters matched when the mount order changed. The 20 mounts
checked 5,800 reads after warmup and 266 files after read-only
reimport.

| Raw counters | SHA-256 |
| --- | --- |
| Forward mount order | `e4d35b1b4218ac400c881040414a741b85bea81508174b701812fdf0623db139` |
| Reverse mount order | `be4df9e066a3f31c41bcc3a02167502a91ebc48d2798c55174b22f705217109c` |

#### Separate owner misses from guest block reads

Use the same stock and trial builds and seed. In a private runtime,
choose `--orders clock reverse` and run each of these backing modes
with and without `--reverse`. For this two-case selection, `--reverse`
swaps the cases but leaves the build order within each case unchanged.

| `--backing` | Where to create `SCRATCH` | Preparation before each return pass |
| --- | --- | --- |
| `tmpfs` | tmpfs | Leave the backing member alone |
| `ext4-warm` | Guest ext4 | Sync and read the backing member; verify all its pages are resident |
| `ext4-cold` | Guest ext4 | Sync and drop only the backing member's file pages; verify none remain resident |

The fixture uses `mincore` on the backing file, not on the files in
the TideFS mount. It samples `/proc/<owner>/io` and the ext4 partition's
block counters around the read phases, after preparing the backing
file. The partition counters can include other guest I/O; the process
counters cover the whole owner, not just payload reads. Neither source
measures how much data the host's physical disk read. The fixture does
not time the reads.

On Linux `7.0.0-44-generic`, the owner-cache counts matched across all
three backing modes and both mount orders. The trial recorded 274
misses in clock order and 21 in reverse clock order; stock recorded 24
in both. With warm ext4 backing both builds recorded zero partition
read bytes during the measured phases. The owner recorded zero
storage read bytes on warm ext4 and tmpfs.

| Cold ext4 return order | Stock guest block reads | Trial guest block reads |
| --- | ---: | ---: |
| Clock order | 0.67–1.20 MiB | 35.95–36.73 MiB |
| Reverse clock order | 1.02–1.21 MiB | 1.41–2.81 MiB |

The ranges cover the two mount orders and all measured phases, not
just the returning-file passes. The owner process's `read_bytes`
confirmed the extra reads in both cases. In reverse clock order, three
fewer owner-cache misses still meant more guest block I/O. Retain the
stock policy. Across 24 mounts, all 6,960 reads after warmup and 798
file checks after read-only reimport matched.

| Raw counters | SHA-256 |
| --- | --- |
| Cold ext4, forward mount order | `efd7a66471365fe08d0c8b6fa02a406e7d935f7a29623d4d45c42135f9dbdc34` |
| Cold ext4, reverse mount order | `6b5086c621451ed46e3b0639b7e8f8dee60f289eedcc55073761f77ebc9fbfb2` |
| Warm ext4, forward mount order | `d9fe42422b21e8d6df6e22952f746c0c537aeb554b8d5283c5fd54fa5cd9c681` |
| Warm ext4, reverse mount order | `73d7effed6c4b6818a73bab5d39891f7d1aef02dfba60276b96f1b213d8c3a3e` |
| tmpfs, forward mount order | `31315c3b77cf29619203e08d25413bd74dfaf734fffbb4839342f220572af8cb` |
| tmpfs, reverse mount order | `6d8e6bee60234ec0d4985ea0f8bf07f3a5e42038010510f1819d8188a071e649` |

### Distinguish a local window refusal from a read failure

In both mixed-read runs, all fill refusals occurred on the first pass,
while warming a second 8 KiB window or reading across its edge. Each
affected turn contributed three refusals. The cache had 7,920 bytes of
room in the pre-shift build and 3,824 bytes in the shift and reclaim
builds after admitting the first window. The extra three refusals in
reclaim came from one more turn hitting that boundary.

Reproduce the local-room decision with the reclaim build. Repeat with
`--reverse` to switch the order of the two room settings.

```sh
python3 -B validation/mounted-ram-admission/window-refusal.py CLI SCRATCH
```

With 3,824 bytes free in the dataset cache, the owner counted three
`window_refused_fills` and kept the original window. The reads returned
exact bytes. There were no evictions, pressure deferrals, failed credit
retries, or sibling grants. With 12,016 bytes free, the second window
filled and both windows hit on revisit. Both orders matched, and all 260
file checks after read-only reimport passed on Linux `7.0.0-44-generic`.

With the counter enabled, the tight case reports three
`window_local_room_refusals` and the spare case reports zero. The live
views agree, and older clients preserve the field when the owner sends
it. A newer client still sees it absent when the owner predates it.
The mounted sibling-credit fixture reports one pressure deferral and
one 4 KiB grant, with no local-room refusal.

## Verify on Linux FUSE

Use `--initialize-slots` to check refusal on a live unconfigured FUSE
mount, race two initializers after export, and check the slot roster
and count changes.

Run as root in a disposable Linux guest with `/dev/fuse`, `findmnt`,
`unshare`, and Python 3. The private tmpfs avoids touching the host's
policy or Pool manifests.

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run
  mkdir /run/tidefs
  exec python3 validation/mounted-ram-admission/run.py "$1" "$2"
' sh "$tidefsctl" "$scratch"
```

The runner checks exact bytes and both cache charges on two simultaneous
Pool owners; lock release on clean export and on `SIGKILL` with data still
resident; and exact reopen on both members. It also checks missing slots,
malformed policy, a zero limit and absence of policy. These checks do not
measure performance or establish limits across clustered owners.

On Linux `7.0.0-44-generic`, the build at `tidefs/tidefs@768fa7c883`
reported the same bypass reason in full text, full JSON, and cache-only
JSON. An occupied slot produced `slots_busy` even after the other Pool
exported. Reimport reserved the free slot and cleared the reason. Missing
slots and a malformed policy reported `policy_error`; a zero limit
reported `policy_disabled`. The bypassed reads returned exact bytes with
no retained payload or inode charge.

Append `--change-slot-count` to check a refused update with an active
FUSE reservation, an update after drain, and fresh mounts at zero and at
one slot. The [managed ublk test](../clustered-ublk-cut/README.md#change-the-host-ram-slot-count-after-drain)
checks the same lock in the peer reader.

Append `--rebuild-ram shared` to check a degraded mirror beside an ordinary
Pool with one host slot. The degraded mount must return exact bytes and
reject writes while the slot is held, without retaining payload or inode
records. The open mount stays uncached after the healthy Pool exports. A
fresh rebuild-only import can reserve that slot and complete a receipt-backed
replacement without admitting namespace writes. The replacement and survivor
must reopen with exact bytes. Use `--rebuild-ram control` with the old build
to reproduce the unbudgeted retention.

Pass `--strict-root-remount preserved` after the scratch path to test the
root's coherency profile. A strict root retains no payload before or after
a clean Linux unmount and a remount on the same Pool owner. The owner
keeps its host reservation for inode records and other mounts. A neighbor
bypasses retention while the slot is held; after export, a fresh neighbor
import can take the slot. Use `--strict-root-remount control` with the old
binary to reproduce the 64 KiB payload retained after remount.

The runner separately bind-mounts a replacement runtime directory, policy
directory, slot, and `limit` file. In each case the next owner must bypass
retention and read exact data. In the directory cases the original slot
stays locked until its owner exports, and a fresh mount can then reserve
it again.

Add `--snapshot-ram shared` to verify that a read-only snapshot export
shares the slot with ordinary live mounts. The snapshot reads exact bytes
without retention when a live mount holds the slot. A fresh export can
then reserve it and force the live mount to bypass retention. The test
reopens the live dataset and verifies that it contains the later data,
not the snapshot bytes. Use `--snapshot-ram control` with the old binary
to reproduce the unaccounted snapshot mount.

### Share one slot across two read-only snapshot exports

Use the runner from `experiment/fuse-snapshot-cell` at
`tidefs/tidefs@7a6911afd`. Run `--snapshot-ram whole-control` with
`tidefs/tidefs@cb933266b` and `--snapshot-ram cell` with the experiment.
Give each run a fresh private `/run` and disposable ext4 scratch space.

On Linux `6.8.0-147-generic`, the stock build let the first snapshot
reserve the whole 40 MiB slot. The second snapshot read without retention.
The candidate let two snapshots from separate Pools reserve one 128 KiB
cell each in the same slot. Unmounting the second returned its cell and
left the first reserved. A third, ordinary Pool owner bypassed retention
while the snapshots were mounted. All live and snapshot reads were exact;
cold read-only imports returned the later live bytes, not the snapshot bytes.

The candidate shares the existing Pool/dataset lock with managed peer
readers. The root-only lock tests verified duplicate rejection and slot
release; the two FUSE exports used distinct identities. This covers the
mounted clean-cache governor, not process memory or the kernel page cache.
Cache-core tests and the `MountedRamSlots.v` checks passed. No performance
or cluster-wide accounting claim is made.

| Artifact | SHA-256 |
| --- | --- |
| Control CLI | `84daa7ed26ccbe3c9184d9df5cc3af4bb15ef9bc1556b7e4a52e8877544814a5` |
| Candidate CLI | `46b4aad2e2846df0fe073d2270211cca2a091dc5ea1ce70e2a2b4ed11d027603` |
| Fixture | `27a743962ef499dbd1082a0bf346f6981e88f88378b6556d1a7f2c0474b8bfe1` |
| Control console | `bf64654bfdf76eb1af60e13ce4208969dc4fdade89b2504f3f811c7b92eb8de1` |
| Candidate console | `4e6ba104d7114c36d13d02082928ed3cec4b7186869fb11530a4238bc9557664` |

### Measure retained read windows

Use `--read-window control` on the build before partial read retention
and `--read-window reuse` on the new build. The test scans 16 pages of
a 2 MiB file and reads a different 4 KiB page twice. Only the second
read can fill the window. It times 256 more reads on the same descriptor,
including a `DONTNEED` hint before each read, and checks daemon activity
to exclude Linux page hits. It checks bytes across both window edges,
a write, truncation, sparse extension and read-only reimport. The timing
covers forced warm reuse, not a cold scan or a filesystem comparison.

Run `--read-window header-control` on the build that retains windows
at nonzero offsets and `--read-window header` with header reuse enabled.
Both repeat the first 4 KiB of a 2 MiB file and check that a 12 KiB
read at offset zero returns all three pages. The new build must serve
all 256 forced header probes from one copy before the larger read.

The header and interior window checks compare current payload counts
and bytes in text and JSON. `--siblings` checks whole files before and
after child unmount and refill. With no concurrent readers, the retained
payload and table bytes must add up to the Pool charge.

Use `--read-window pair-control` with the one-window build and
`--read-window pair` with paired windows. Alternate between page zero
and page 37 of the same file. The control must miss all 256 timed
reads. The new build must hit all 256 and charge 8 KiB plus tables.
Check the gap, a read past the header, invalidation of both halves,
truncation, sparse extension and read-only reopen.

Run `--read-window adjacent-control` on the split-only build and
`--read-window adjacent` on the new build. Warm pages 36 and 37, then
request both in one 8 KiB read. Expect one miss on the control and one
hit with the new build. Asking for a third page must still miss.

Compare `--read-window turnover-control` on the previous build with
`--read-window turnover` on the new build. Read a different page twice,
then return to page 37. Switch sides of page 37 on each of 32 rounds.
Expect 32 hits on page 37 instead of none and 32 fills instead of 64.
Check the charge after the first replacement and after the last round.

Run `--read-window interior-control` on the build that can pair a
header with a later page. Run `--read-window interior` with two interior
ranges. Use pages 23 and 37. The 256 alternating reads must change from
misses to hits. Check the preceding page, the gap and both edges before
writing to page 37. The write must discard both windows.

Run `--read-window interleave-control` with the single-hint build and
`--read-window interleave` with four hints. The test scans four files
without retaining a copy, then cycles through four 4 KiB ranges on
separate descriptors. It drops the clean Linux page before each read.
The control must miss all 256 timed reads. The new build must hit all
256, then discard only the modified file's window after a write. Both
must return all four files' exact bytes after read-only reimport.

Use `--read-window interleave-layouts` to compare the live entry counts
in text and JSON. Start with one window on each of three files. Add a
second window to one file and three windows to a fourth file. Status
must show two single-window entries, one pair and one triple, with
seven windows in total. Overwriting one byte in the middle of the triple
must release all three of its windows and leave the other four intact.

Use `--replacement one-bit` on the single-chance build and
`--replacement frequent` with two chances. Fill all 256 entries and
force a hit on each, with one extra hit on the oldest, shortest file.
Insert another file. The control must evict the 4 KiB file. The new
build must evict an 8 KiB file and hit on the short file. Check the
victim by bytes before the next read can refill the cache.

Use `--replacement chances` to check the same scan in text and JSON.
Check the byte counts before reuse, after one and two hits, after the
clock ages the survivors, and after reimport. The payload plus table
bytes must match the Pool charge at each step.

Add `--replacement protect` to the Python command to test the clean
payload policy. The runner fills all 256 entries, drops a reused file's
clean Linux pages while keeping its descriptor open, then reads one more
file. The retained byte total distinguishes eviction of an untouched file
from eviction of the shorter reused file. It also checks the overwrite on
the original descriptor and after reopen. `--replacement insertion-order`
checks the old victim on a control binary.

Add `--attributes` to the Python command to test inode accounting with
two live mounts and one host slot. The admitted mount creates a burst of
directories with a nonzero attribute TTL, then creates one more after
expiry. The test reports inode weights before and after the fill, checks
that the denied mount retains no charged inode state, and verifies exact
attributes and payloads after export and reopen.

Add `--names` to verify the inode charges for an existing name and an
absent name on two live mounts with one host slot. The runner also checks
that the denied mount retains no charged inode state, a rename over a
negative lookup leaves an open file readable, and the renamed file
remains readable after export and reopen.

Add `--strict-negative` to verify that repeated lookups of missing names
do not add inode weight in strict mode. The same Pool must still charge
negative replies in writeback mode. The runner also checks exact file
contents after renaming over a missing name and after reopening the Pool.

Add `--rollback-observations bounded` to check the separate per-mount limit
of 4,096 name and inode observations used for kernel invalidation on live
rollback. The runner sends 4,200 distinct missing-name lookups in strict
mode. Live rollback must refuse twice without changing the files. A write
must still sync, and offline rollback after export must restore the exact
snapshot. `--rollback-observations below-limit` verifies that the same build
can still roll back live with a complete history. Use `control` only with a
build before the limit was introduced. These modes do not measure cached
payload capacity, host RSS, or performance.

Add `--expired-names` to check that a fresh lookup returns the charge
for expired positive names without looking up those names again. The
test keeps the original lookup references open, checks a neighboring
mount that has no slot, and verifies both mounts after export and reopen.
On Linux `7.0.0-44-generic`, the old build charged 19,886 bytes before
the fresh lookup and 20,120 after it. With `tidefs/tidefs@921b93f6f`,
the charge went from 19,886 to 746 bytes. This measures the daemon's
inode allowance, not process RSS or latency.

Add `--siblings` to test the payload limit in one live Pool owner. The
runner warms a file in a child dataset, then reads 170 files of 96 KiB
and one file of 80 KiB in the root dataset. The changed charge shows
the root replaced one of its own entries instead of bypassing retention
or exceeding 16 MiB. The child retains its 64 KiB charge. Unmounting
the child releases only its charge; a read-only remount reads the same
bytes and charges them to the same dataset. The Pool keeps its one host
slot until export. This checks retained daemon payload, not latency or
the kernel page cache.

The same run checks `mount_activity` in JSON against `active mounts`
in text status. The root recorded 171 misses, one eviction and no hits.
Reading the child again added one hit to the child alone. The root's
counters stayed the same across child detach and remount. The child's
first read on the new mount showed one miss and no hits. A repeat gave
it one hit and brought the Pool total to two.

The sibling check also compares `mount_residency` to `mounted payload`
under each dataset. On a quiet Pool all 15 gauges summed to the Pool
totals. After replacement the root held 16,695,296 payload bytes. The
child held 65,536 bytes with one eviction chance left. Its remount
started with zero chances and gained one on the first hit. The root's
payload stayed the same.

With those two datasets charged, compare `pool status` against
`tidefs/tidefs@d3c72a7ae`. Alternate text and JSON, discard the first
two calls of each kind and time 24 of each. Reverse build order on the
second run. Median CLI times including JSON decoding were 50.42 and
50.40 ms before, 50.35 and 50.35 ms after. Text medians were 50.23 and
50.09 ms before, 50.13 and 50.10 ms after. Compact JSON grew from 3,828
to 4,494–4,495 bytes. The timings include process startup and the wait
for the owner. They don't isolate the cost of grouping live gauges.

Add `--table-charge funded` to read 32 files and observe both payload and
table charges. Overwriting 31 files releases their payload charges but
keeps the tables charged. Overwriting the last file releases both. A
fresh read charges the new payload and tables, and read-only reopen
checks the committed bytes. Use `--table-charge control` on a build that
charges only payload.

Add `--pool-payload` to verify the 32 MiB whole-file ceiling with three
mounted datasets. The root and one child leave too little room for the
other child's 64 KiB fill. Its first read leaves every charge unchanged.
The second takes one cold 96 KiB entry from a larger sibling. Drop clean
Linux pages before rereading to check two daemon hits on the same handle,
one before and one after a sibling unmount. Reopen all three read-only.

Use `--refused-refill` to repeat with 256 small files resident in the
third dataset. The first refusal must not drop a local victim. On repeat
the child also replaces one 4 KiB entry to stay within the entry bound.

Use `--separate-pools` to admit two live owners at the same time. Read
64 KiB from each: one header from a larger file and one whole file. Check
that reading one leaves the other's inode and payload counters and
charges unchanged. Reimport the second Pool and check that the first
still serves its header and keeps its earlier hit count.

Alternate 80 KiB reads from two files under Pool pressure. Neither first
refusal can move a charge. After 18 more rounds, the single-refusal
owner (`--window-pressure alternate-control`) must report 36 more
refusals. With `--window-pressure alternate`, expect two grants on
the first retry pass and 34 hits in the next 17 rounds. Check two more
hits after unmounting a sibling and verify file contents after reimport.

Use `--window-pressure control` before window exchange and
`--window-pressure funded` with exchange enabled. Both fill the child
caches first and read a larger file on the `noatime` root. Repeating a
32 KiB read must not evict a 96 KiB entry. Changing the length to 64 KiB,
then changing the offset, must leave the charges unchanged on each first
refusal. The control must refuse 17 further attempts. With exchange
enabled, the next repeat can take one cold entry. Check 16 hits before
unmounting a sibling and one after, then reopen all three datasets.

Add `--sibling-inodes` to test the 4 MiB inode allowance on the same
pair of mounts. The runner reads 93 distinct 48 KiB extended attributes
from the root dataset, checking the per-dataset charges after every
read. On Linux `7.0.0-44-generic` with `tidefs/tidefs@7057cf20a`, the
root reached 4,163,658 bytes of charged inode state. The sibling stayed
at 49,909 bytes throughout. Unmounting the sibling removed only its
charge. After a read-only remount, rereading the exact attribute restored
the sibling's charge without changing the root's post-mount charge.
The host slot stayed reserved until Pool export. These are retained
cache weights, not process RSS or a latency measurement.

To compare repeated reads at that limit, run `--sibling-inodes-control`
on the build before local slot reuse and `--sibling-inodes` on the new
build. Both check 256 reads of the last 48 KiB attribute through one open
file descriptor, then detach and reopen. The rate includes checking the
bytes. The p95 measures the `os.getxattr` call. Neither includes setup.

On Linux `6.8.0-147-generic`, four pairs alternated which build ran first.
The Rust 1.88 development builds differed only in `inode_cache.rs`. In
each run the control missed on all 1,024 inode probes and the change hit
on all 1,024. The median rate rose from 1,904 to 2,288 reads/s; median
p95 fell from 553 to 471 µs. A single syscall can issue several probes.
These short runs don't measure scan cost, optimized builds or parity with
other filesystems.

Run `--inode-balance alternate-control` with one reuse hint and
`--inode-balance alternate` with four hints. With the root inode cache
under pressure, open four more files using `O_PATH`. Each first probe
must miss without displacing a resident. Cycle through the descriptors
four times, then check 256 strict `fstat` calls. Expect 256 misses with
one hint and 256 hits with four. Verify the quiet sibling's charge,
distinct inode numbers and exact attributes after read-only reimport.

Check `pressure_replacements` in both status formats. Opening the four
paths must leave the count unchanged. The four warm-up rounds must add
four replacements, and the next 256 calls must add none. A read-only
reimport must start at zero.

To check adaptation, run `--inode-balance control` on the build before
byte-weighted replacement and `--inode-balance weighted` on the new build.
The test scans 93 files with `stat`, rereads one frequent record during
the scan, then revisits the last eight files twice. The second pass must
miss on the control and hit without a miss on the new build. Both must
keep the frequent record, leave the quiet child's charge unchanged and
return the stored values after read-only reimport. The elapsed time covers
eight `stat` calls, not the initial scan or the cost of learning.

Use `--inode-refill protected` to check a refused inode ARC replacement
on three mounted datasets. Fill the root ARC to 1,024 entries, then read
the siblings' extended attributes until little of the 8 MiB inode
allowance remains. A larger root attribute must read back exactly without
changing any dataset's retained charge. The test also checks read-only
reopen. For the pre-fix build, use `--inode-refill control`: the same
request reads back exactly but drops one 128-byte root inode entry.

## Verify cache credit after joined root close

Run the private `/run` fixture with `--joined-root-credit released-rw` and
`--joined-root-credit released-ro`. Use `control-rw` and `control-ro` with
the unchanged binary to reproduce the retained charges. The fixture
warms the root and a child mounted at a separate path, then unmounts and
joins only the root. It checks both cache charges, the original child
descriptor, the same Pool PID, and the host slot. Remounting the root
must return the original file and attribute, and may use cache again.

On Linux `6.8.0-147-generic`, the unchanged build kept 36,113 B (writable)
or 35,581 B (read-only) of root inode state and 65,724 B of root payload
and tables. The fixed build released both categories. The child kept its
inode and payload charges, and clean export released the host slot.

| Check | Log SHA-256 |
| --- | --- |
| Writable control, `tidefs/tidefs@d360209bb` | `94cd6d09b1acd5bb27540827ea6607193df5d4b01c72f1589955bf3d2932f118` |
| Read-only control, same binary | `5de8bbb5b7d7f0d637e7db52434da4a844803ed311bdf1ee04c85cd442e4aee1` |
| Writable fixed, `tidefs/tidefs@cf59bd82d` | `7062ae4a57edefe7d3a78334c67e9cd7efa30c6c8eb460a0bdddd9f309be6e2b` |
| Read-only fixed, same binary | `942d7f85f1cdb132ca79a041651513dccfb14f52c90fbd7eb27a5fe44efeb46f` |
| Strict root remount, same binary | `4c2acb25716d364d22666230b5550f1ea1d2c2a8854b083886e4592a0ea2fb7d` |
| [Joined root close and sync fault](../power-cut/README.md#joined-root-close-fence-the-attached-volume-after-a-failed-final-barrier), same binary on Linux `7.0.0-44-generic` | `972db2fee252e17ad07443ab8eff78127f822b88ace9b74ae0bc2e2253a9cd69` |

The separate `--siblings` fixture now checks the new child entry before
and after a cache hit. The first read restores the payload and table
charges with no second chance. A second read reaches the daemon cache
and restores the previous eviction priority without another fill. The
root’s exact charge stays fixed across detach and remount. Both the
original `tidefs/tidefs@d360209bb` binary and the current build at
`tidefs/tidefs@48474a4c1` passed with the corrected fixture on Linux
`6.8.0-147-generic`. These checks do not qualify cache performance.

## Verify release of drained whole-file cache tables

On an isolated Linux guest with `/dev/fuse` and mount permission, run:

```sh
cargo test --locked -p tidefs-posix-filesystem-adapter-daemon --lib \
  mounted_release_frees_drained_read_cache_tables -- --ignored --nocapture
```

The test holds open 64 files with exact 4 KiB payloads. It checks the
dataset charge as the handles close, then reopens one file to verify
exact bytes and a fresh cache fill. A separate dataset's charge stays
unchanged. The control builds the same test with only table release
reverted.

On Linux `7.0.0-44-generic`, both builds reached 112 hash-table slots and
64 queue slots. After the last close, the control retained both tables
despite reporting zero charged payload. The fix dropped both capacities
to zero, including after the refill and close. A full invalidation also
releases the tables; a unit test covers that path. These capacities do
not measure process RSS or latency.

| Artifact | SHA-256 |
| --- | --- |
| Fixed Linux FUSE test log | `c9651b382fd060014446884a961ac5ee4dcb7e735bc098d3d11e98caa721e3c2` |
| Matched control log | `1fcca5cd3b85683413c1f0ddcb71ac190cea49629997610da5f5cff38dec0eea` |
| Linux FUSE test log after rebase | `e69172c399c9c9ff142a32d6d913362a0690e3f724b20c2fdfa00667a14ec3b8` |
| Read-cache unit test log after rebase | `8447dcfe361cfef955096eb8822c389414e7ffa19b43af132c801611f46245a5` |

## Compare two warm ranges with OpenZFS

A window hit still requires a FUSE round trip when Linux has dropped the
file page. On `tidefs/tidefs@7dfc0a43b`, TideFS delivered 12.9% of
OpenZFS throughput in that case, with 5.20 times its p95 latency. With
ordinary warm reads TideFS delivered 2.40 times the throughput at 0.33
times the p95, but those reads never reached the TideFS owner.

Use a disposable guest with no imported ZFS pools. Build the release
binary, then run [warm-reads.py](warm-reads.py) as root. Use a fresh
private runtime and set `scratch` to an existing directory. The test
creates both member files there.
The OpenZFS pool is visible to the guest until export.

```sh
cargo build --release --locked -p tidefsctl
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run
  mkdir /run/tidefs
  exec python3 -B validation/mounted-ram-admission/warm-reads.py "$@"
' sh "$CARGO_TARGET_DIR/release/tidefsctl" "$scratch"
```

The run used Rust 1.88.0, Python 3.12.3 and OpenZFS 2.2.2-0ubuntu9.5
on one Linux 6.8.0-147-generic guest with nine vCPUs and 24 GiB RAM.
Each filesystem used a single 256 MiB sparse file on the same ext4
filesystem. OpenZFS used `ashift=12`, BLAKE3 checksums and no compression.
Both mounts disabled atime for the reads. The test wrote the same 2 MiB
file, ran `fsync`, exported and reimported before timing.

One buffered reader alternated between pages 23 and 37. The test
reversed the filesystem order after each pair of batches. Both sides got 64 untimed reads
before each batch. Throughput includes Python timing, byte checks and,
for the second case, `POSIX_FADV_DONTNEED` on the requested page before
each read. The p95 covers only the 4 KiB `pread` call. No compilation or
fixture setup ran in the timed batches.

| Reads per batch | Filesystem | Batch ms, runs 1–4 | Reads/s, runs 1–4 | p95 µs, runs 1–4 | Median reads/s | Median p95 µs |
|---|---|---|---|---|---:|---:|
| 65,536 warm | TideFS FUSE | 281.852, 278.885, 290.257, 248.567 | 232519, 234993, 225786, 263656 | 5.065, 5.026, 5.199, 2.650 | 233756 | 5.046 |
| 65,536 warm | OpenZFS | 674.731, 676.652, 669.086, 643.750 | 97129, 96853, 97949, 101803 | 15.156, 16.257, 15.487, 14.544 | 97539 | 15.322 |
| 4,096 with advice | TideFS FUSE | 370.266, 348.891, 347.041, 347.042 | 11062, 11740, 11803, 11803 | 104.248, 89.468, 89.786, 86.411 | 11771.5 | 89.627 |
| 4,096 with advice | OpenZFS | 102.873, 49.660, 40.852, 40.257 | 39816, 82480, 100265, 101746 | 56.680, 19.399, 15.075, 8.903 | 91372.5 | 17.237 |

Each advised batch produced 4,096 TideFS owner hits with no further
fills or misses. OpenZFS reported one ARC demand data hit per read in
both cases. The advised OpenZFS timings varied, but its slowest batch
still beat the fastest TideFS batch. These are end-to-end single-reader
results, not isolated cache lookup times. They do not establish parity,
compare Ceph or qualify a native mount.

### Single handle lookup

The same command and guest settings above compared `tidefs/tidefs@e737dcb33`
with the single-lookup and pending-data fixes on that base. Each release
build ran four alternating pairs against OpenZFS. The previous build ran
first. The changes removed a lock acquisition but showed no speedup.
On the advised reads, TideFS went from 11,328 to 10,716 reads/s and
from 97.3 to 108.6 µs p95. The run ranges overlapped. All 4,096 reads
per batch still hit the owner. The normal warm case did not reach it.

| Build, case | Filesystem | Batch ms, runs 1–4 | Reads/s, runs 1–4 | p95 µs, runs 1–4 | Median reads/s | Median p95 µs |
|---|---|---|---|---|---:|---:|
| Before, warm | TideFS FUSE | 307.759, 266.366, 278.108, 279.726 | 212946, 246038, 235650, 234287 | 5.698, 4.326, 4.781, 4.068 | 234968.5 | 4.553 |
| Before, warm | OpenZFS | 678.470, 767.337, 634.310, 617.152 | 96594, 85407, 103318, 106191 | 18.261, 19.515, 16.635, 9.956 | 99956.0 | 17.448 |
| Before, advised | TideFS FUSE | 360.619, 373.995, 362.539, 335.141 | 11358, 10952, 11298, 12222 | 95.781, 110.974, 98.915, 86.158 | 11328.0 | 97.348 |
| Before, advised | OpenZFS | 46.668, 43.843, 41.209, 42.603 | 87769, 93424, 99396, 96143 | 15.507, 17.443, 8.656, 18.690 | 94783.5 | 16.475 |
| After, warm | TideFS FUSE | 227.927, 243.705, 230.184, 260.614 | 287530, 268915, 284711, 251468 | 2.331, 2.435, 2.324, 4.515 | 276813.0 | 2.383 |
| After, warm | OpenZFS | 584.394, 573.580, 558.476, 601.749 | 112143, 114258, 117348, 108909 | 15.944, 9.488, 15.470, 15.782 | 113200.5 | 15.626 |
| After, advised | TideFS FUSE | 442.129, 391.686, 373.220, 336.982 | 9264, 10457, 10975, 12155 | 128.989, 110.348, 106.754, 87.831 | 10716.0 | 108.551 |
| After, advised | OpenZFS | 47.286, 51.606, 39.845, 38.785 | 86621, 79371, 102799, 105607 | 14.368, 19.353, 14.275, 11.385 | 94710.0 | 14.322 |

Relative to OpenZFS, advised throughput went from 0.120× to 0.113×
and p95 from 5.91× to 7.58×. Warm throughput went from 2.35× to
2.45× and p95 from 0.26× to 0.15×. Neither case isolates lock cost.

### Non-root reader

On `tidefs/tidefs@d4b99d0a8`, a non-root reader caused the owner to open
its process status file on each `noatime` read. After deferring group
resolution, the owner opened it four times instead of 68 for four misses
and 64 window hits. To check this outside the timed runs, trace the
mounted owner with `strace -f -e trace=openat -P /proc/$reader/status -p "$owner"`
after opening the file. Start with cold windows and run 68 advised reads.

Append `--non-root` to the command above for both release builds. Use
this version of the script with the parent binary too. The harness adds
`allow_other`, opens both files as root, then runs the read batches as
UID and GID 65534 without supplementary groups. This checks reads on open
handles, not permission to open a file. The owner resolves the caller
within each request that needs it. Its read histogram now includes that
work on misses. The table measures `pread` from the client.

Run the parent then the change, then reverse the order. Each invocation
alternates TideFS and OpenZFS four times under the guest settings above.
In the first set, advised TideFS throughput fell from 6,695 to 4,983.5
reads/s. In the reverse set it rose from 7,177.5 to 10,510.5. Both
filesystems had slow warm runs in the first set. The eight-run medians
below include them. The lookup count is more conclusive than the timing.

| Build, case | Filesystem | Median reads/s | Median p95 µs |
|---|---|---:|---:|
| Before, warm | TideFS FUSE | 230330.5 | 4.8160 |
| Before, warm | OpenZFS | 98224.0 | 15.9395 |
| Before, advised | TideFS FUSE | 7033.0 | 177.1615 |
| Before, advised | OpenZFS | 82809.0 | 16.7375 |
| After, warm | TideFS FUSE | 216472.5 | 5.4180 |
| After, warm | OpenZFS | 79006.0 | 22.1960 |
| After, advised | TideFS FUSE | 9374.0 | 140.4920 |
| After, advised | OpenZFS | 82036.5 | 16.5865 |

Relative to OpenZFS, advised throughput went from 0.085× to 0.114×
and p95 from 10.58× to 8.47×. Warm throughput went from 2.34× to
2.74× and p95 from 0.30× to 0.24×. Linux served those warm TideFS
reads without calling the owner. Each advised batch had 4,096 window
hits and no misses.

| Build, case | Filesystem | Runs | Batch ms | Reads/s | p95 µs |
|---|---|---|---|---|---|
| Before, warm | TideFS FUSE | 1–4 | 320.665, 295.078, 336.911, 313.838 | 204375, 222097, 194520, 208821 | 5.899, 4.774, 6.553, 5.489 |
| Before, warm | TideFS FUSE | 5–8 | 274.347, 268.205, 268.903, 274.710 | 238880, 244350, 243716, 238564 | 4.625, 4.508, 4.379, 4.858 |
| Before, warm | OpenZFS | 1–4 | 648.349, 635.843, 756.095, 705.869 | 101081, 103070, 86677, 92844 | 10.889, 10.871, 20.465, 16.707 |
| Before, warm | OpenZFS | 5–8 | 658.339, 676.326, 650.795, 698.806 | 99548, 96900, 100701, 93783 | 15.353, 16.140, 15.739, 16.682 |
| Before, advised | TideFS FUSE | 1–4 | 651.229, 598.991, 592.629, 625.118 | 6290, 6838, 6912, 6552 | 211.161, 190.784, 182.745, 195.857 |
| Before, advised | TideFS FUSE | 5–8 | 569.397, 572.002, 572.515, 565.059 | 7194, 7161, 7154, 7249 | 170.415, 171.578, 170.093, 168.674 |
| Before, advised | OpenZFS | 1–4 | 48.263, 49.217, 51.698, 51.668 | 84869, 83223, 79230, 79276 | 10.478, 11.954, 19.972, 19.950 |
| Before, advised | OpenZFS | 5–8 | 49.711, 45.299, 45.759, 51.072 | 82395, 90422, 89512, 80200 | 17.663, 14.379, 15.812, 20.006 |
| After, warm | TideFS FUSE | 1–4 | 298.608, 1674.414, 2411.604, 724.010 | 219472, 39140, 27175, 90518 | 5.272, 30.222, 27.122, 15.770 |
| After, warm | TideFS FUSE | 5–8 | 254.607, 306.999, 268.300, 271.590 | 257401, 213473, 244263, 241305 | 2.563, 5.564, 4.152, 4.669 |
| After, warm | OpenZFS | 1–4 | 949.610, 2760.905, 1013.121, 958.080 | 69014, 23737, 64687, 68403 | 26.270, 68.542, 29.735, 28.695 |
| After, warm | OpenZFS | 5–8 | 677.389, 736.378, 590.572, 594.736 | 96748, 88998, 110970, 110193 | 16.484, 18.122, 13.595, 12.763 |
| After, advised | TideFS FUSE | 1–4 | 951.883, 950.920, 723.635, 481.282 | 4303, 4307, 5660, 8511 | 465.415, 195.361, 165.030, 161.447 |
| After, advised | TideFS FUSE | 5–8 | 367.624, 385.510, 394.007, 400.112 | 11142, 10625, 10396, 10237 | 103.726, 115.465, 119.537, 119.045 |
| After, advised | OpenZFS | 1–4 | 50.545, 135.265, 43.814, 45.706 | 81036, 30281, 93487, 89617 | 17.540, 78.590, 8.977, 10.940 |
| After, advised | OpenZFS | 5–8 | 47.324, 53.938, 59.088, 49.327 | 86552, 75940, 69320, 83037 | 12.155, 18.095, 17.141, 16.032 |

### Disabled slow-request timing

With slow-request diagnostics off, the owner made 2,066 `clock_gettime`
calls instead of 3,090 across 1,024 window hits. Both traces counted
1,024 `read` and 1,024 `writev` calls. The regular read histogram still
uses the clock. In a separate run with `TIDEFS_FUSE_SLOW_REQUEST_DIAGNOSTICS=1`
and `TIDEFS_FUSE_SLOW_REQUEST_MS=1`, the owner logged a completed `READ`
at the threshold. No periodic active report appeared during that run.

Use the non-root workload above. For counts, attach `strace -f -c -p "$owner"`
after the first eight advised reads and detach after another 1,024. For
timing, run without tracing in both build orders. Both builds used
`tidefs/tidefs@d4b99d0a8` with the adapter change and reader script from
`tidefs/tidefs@c37c53ab2`. Only the second build skipped the disabled timer.

Advised throughput fell from 10,825.5 to 9,222 reads/s across eight runs.
Median p95 rose from 102.44 to 135.50 µs. OpenZFS throughput also fell in
the first set. In reverse order, TideFS reached 11,365.5 versus 11,309
reads/s before the change. These results don't establish a speedup.
Relative to OpenZFS, advised throughput went from 0.111× to 0.103× and
p95 from 7.73× to 12.92×. Ordinary warm reads bypassed the owner.

| Build, case | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before, warm | TideFS FUSE | 277940.0 | 2.3805 | 235.779, 225.608, 231.433, 272.918, 235.441, 236.417, 235.805, 240.581 | 277955, 290486, 283175, 240131, 278354, 277205, 277925, 272407 | 2.400, 2.371, 2.390, 4.191, 2.367, 2.365, 2.361, 2.609 |
| Before, warm | OpenZFS | 108787.5 | 15.1880 | 696.114, 604.550, 622.825, 574.781, 573.599, 600.310, 580.459, 664.069 | 94145, 108405, 105224, 114019, 114254, 109170, 112904, 98689 | 19.688, 16.132, 15.930, 9.711, 9.077, 14.446, 9.722, 19.085 |
| Before, advised | TideFS FUSE | 10825.5 | 102.4400 | 382.895, 448.267, 375.145, 364.820, 344.629, 342.469, 392.290, 381.639 | 10697, 9137, 10918, 11227, 11885, 11960, 10441, 10733 | 100.334, 145.241, 104.546, 98.059, 87.497, 86.377, 105.802, 105.941 |
| Before, advised | OpenZFS | 97151.0 | 13.2475 | 42.994, 43.300, 42.819, 42.257, 41.750, 40.765, 40.843, 42.066 | 95269, 94596, 95658, 96931, 98107, 100477, 100287, 97371 | 13.934, 14.372, 13.321, 13.174, 12.758, 12.808, 12.655, 14.278 |
| After, warm | TideFS FUSE | 222337.5 | 4.8755 | 262.472, 451.220, 259.363, 553.188, 410.925, 282.409, 308.238, 263.851 | 249688, 145242, 252681, 118470, 159484, 232060, 212615, 248383 | 4.462, 13.997, 2.956, 14.129, 9.250, 3.429, 5.289, 2.814 |
| After, warm | OpenZFS | 92564.5 | 17.8090 | 618.161, 661.231, 761.893, 804.549, 1230.605, 774.982, 617.672, 601.347 | 106018, 99112, 86017, 81457, 53255, 84565, 106102, 108982 | 13.540, 16.232, 20.318, 21.359, 38.330, 19.386, 12.899, 9.164 |
| After, advised | TideFS FUSE | 9222.0 | 135.4995 | 536.026, 558.553, 696.169, 954.319, 365.422, 350.580, 355.483, 379.161 | 7641, 7333, 5884, 4292, 11209, 11683, 11522, 10803 | 168.867, 179.947, 215.053, 446.078, 102.132, 89.875, 95.879, 96.882 |
| After, advised | OpenZFS | 89561.5 | 10.4845 | 107.757, 49.276, 55.712, 71.357, 41.929, 42.667, 42.296, 41.088 | 38011, 83123, 73521, 57401, 97689, 96000, 96842, 99688 | 42.893, 11.634, 20.513, 30.279, 9.085, 9.335, 8.914, 8.204 |

### Skip the governor lock when there is no pressure

Do not adopt the prototype that bypasses the governor mutex on a
no-pressure FUSE admission check. It published one summary bit under
the mutex, after the full budget update. Active pressure, reclaim, and
byte allocations kept their original locked paths.

Compare the prototype with `tidefs/tidefs@9dba62a3c0` on Linux 7.0.0-44
using two read-only Pools. Warm two 4 KiB windows per file, use a
separate file per reader, and advise away the requested page before
each read. In eight rounds per reader count, alternate the order of the
builds. Each batch checks 4,096 timed reads and 64 warmups per reader
against the exact file bytes and the Pool hit counters. Neither build
had a miss or fill during a batch.

| Readers | Median reads/s, baseline | Median reads/s, prototype | Pairs where prototype was faster |
| --- | ---: | ---: | ---: |
| 1 | 11,738 | 11,803 | 3 of 8 |
| 4 | 46,389 | 45,808 | 6 of 8 |

The governor and FUSE admission tests passed. The mounted sibling refill
also kept the same grant and returned exact bytes. This limited hot-path
change did not justify adding a second representation of Pool pressure.

### Governor pressure snapshot

The adapter takes one governor lock instead of three when it admits a
read without inode pruning. Two comparisons disagreed on throughput.
In the non-root workload above, the median advised rate fell from
10,739 to 5,762.5 reads/s. OpenZFS reached 81,152 reads/s in the
second comparison. Its first four runs with the new build had a median
of 30,074 reads/s versus 86,889 in reverse order. The gap remains open.

Run `warm-reads.py --non-root` as above in both build orders. Use the
release sources from the disabled timer comparison with the timer fix
on both sides. Change only the governor and FUSE adapter pressure checks.
The first four runs used the old build first, with compilation between
builds. Runs 5–8 used the new build first, without compilation.

To compare the owners closer together, use `configure('two')` and one
fresh `Pool` per build. Mount both with `noatime,allow_other` and use the
same files, advice, reader and eight warmup reads. Alternate the two open
handles in eight rounds, reversing their order each round. Each batch
had 64 untimed and 4,096 timed reads. Check each owner's counters before
and after the timed batch: 4,096 more window hits, no further fills or
misses. This pair reached 11,600.5 versus 10,837 reads/s with p95 of
95.736 versus 101.662 µs. It does not establish a general speedup.

| Build, case | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before, warm | TideFS FUSE | 230801.0 | 4.6630 | 255.773, 295.356, 263.078, 275.166, 300.353, 528.767, 274.831, 293.315 | 256227, 221888, 249113, 238169, 218197, 123941, 238459, 223433 | 3.288, 5.133, 3.549, 4.413, 4.919, 12.217, 2.912, 4.913 |
| Before, warm | OpenZFS | 98027.0 | 12.8480 | 640.677, 681.390, 681.604, 648.210, 674.093, 663.095, 675.489, 648.125 | 102292, 96180, 96150, 101103, 97221, 98833, 97020, 101116 | 14.406, 18.393, 17.468, 16.057, 11.290, 10.801, 10.152, 9.461 |
| Before, advised | TideFS FUSE | 10739.0 | 110.1245 | 382.415, 374.256, 339.724, 339.102, 512.860, 382.725, 380.406, 544.008 | 10711, 10944, 12057, 12079, 7987, 10702, 10767, 7529 | 109.380, 101.992, 88.568, 88.205, 206.675, 110.869, 111.561, 194.321 |
| Before, advised | OpenZFS | 88252.5 | 14.1560 | 46.033, 45.396, 46.606, 45.128, 48.293, 48.339, 46.220, 47.820 | 88981, 90228, 87886, 90765, 84816, 84735, 88619, 85655 | 17.446, 11.550, 19.358, 19.025, 11.281, 11.668, 13.533, 14.779 |
| After, warm | TideFS FUSE | 194508.0 | 8.3390 | 387.071, 323.925, 351.030, 380.031, 506.260, 323.232, 296.434, 317.015 | 169313, 202319, 186697, 172449, 129451, 202752, 221081, 206728 | 11.147, 7.197, 9.481, 11.483, 13.404, 5.876, 4.727, 5.756 |
| After, warm | OpenZFS | 78901.0 | 18.9770 | 928.410, 887.769, 952.826, 780.366, 661.269, 679.425, 910.501, 733.092 | 70589, 73821, 68781, 83981, 99106, 96458, 71978, 89397 | 26.161, 24.391, 31.211, 18.624, 10.216, 12.556, 19.330, 12.737 |
| After, advised | TideFS FUSE | 5762.5 | 258.6880 | 818.202, 741.251, 837.400, 1024.934, 682.818, 458.488, 453.935, 501.939 | 5006, 5526, 4891, 3996, 5999, 8934, 9023, 8160 | 289.945, 236.553, 280.823, 316.531, 305.237, 147.736, 140.777, 148.388 |
| After, advised | OpenZFS | 81152.0 | 12.2290 | 182.317, 160.633, 118.212, 49.235, 51.776, 47.205, 47.076, 46.985 | 22466, 25499, 34649, 83193, 79111, 86770, 87008, 87176 | 52.045, 45.560, 56.623, 12.282, 12.176, 9.823, 10.154, 10.128 |
| Before, paired | TideFS FUSE | 10837.0 | 101.6620 | 436.704, 378.119, 349.682, 377.808, 405.755, 396.506, 359.538, 362.959 | 9379, 10833, 11714, 10841, 10095, 10330, 11392, 11285 | 156.840, 107.001, 92.266, 105.887, 97.437, 107.380, 95.855, 95.754 |
| After, paired | TideFS FUSE | 11600.5 | 95.7360 | 351.128, 353.369, 407.087, 374.366, 352.788, 351.007, 375.096, 345.995 | 11665, 11591, 10062, 10941, 11610, 11669, 10920, 11838 | 94.572, 93.185, 125.710, 105.999, 91.441, 96.900, 100.969, 92.026 |

### Receive buffer reuse

On `tidefs/tidefs@922ef4a56`, each 4 KiB window hit allocated a new
4 KiB vector. The host now copies the reply into the spare part of its
receive buffer. It copies the same number of payload bytes once, releases
the cache lock, then sends the reply. A reply that does not fit still
uses a vector. No extra pool reservation or session buffer is needed.

For allocation counts, build the existing glibc probe separately:

```sh
gcc -O2 -shared -fPIC -DTIDEFS_PROBE_BYTES=4096 -DTIDEFS_COUNT_REALLOC \
  -DTIDEFS_COUNT_CALLOC validation/auxiliary-pack-zvol/frame-alloc.c -o alloc-page.so
```

In the disposable guest, set `LD_PRELOAD` to the absolute probe path and
`TIDEFS_FRAME_ALLOC_LOG` to a new file for the foreground import process
only. After eight warmup reads, measure the increase in log length around
each advised non-root batch. Each eight-byte record represents one
successful 4 KiB allocation. Compare that count with the owner's window
hit delta. For 64, 1,024 and 4,096 hits, the probe counted 64, 1,024 and
4,096 allocations before the change and zero in all three batches after.
This probe excludes other allocation sizes and does not measure copies.

For timing, remove the probe. Use both release builds in the non-root
comparison and then alternate two owners as in the governor comparison.
The paired median rose from 11,598.5 to 12,116 reads/s and p95 fell from
95.923 to 86.513 µs. Seven of the eight pairs had higher throughput.
In separate runs against OpenZFS, both filesystems got faster. TideFS
reached 11.4% of OpenZFS advised throughput at 11.2 times its p95. The
ordinary warm reads did not reach the TideFS owner.

| Build, case | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before, warm | TideFS FUSE | 243591.0 | 3.4335 | 336.589, 282.755, 275.945, 283.151, 236.102, 237.087, 233.824, 262.475 | 194706, 231776, 237497, 231452, 277574, 276421, 280280, 249685 | 7.483, 4.388, 3.981, 4.518, 2.539, 2.538, 2.536, 2.886 |
| Before, warm | OpenZFS | 100544.5 | 13.4905 | 784.382, 728.203, 750.553, 674.224, 539.178, 565.026, 552.928, 630.837 | 83551, 89997, 87317, 97202, 121548, 115987, 118525, 103887 | 19.441, 16.102, 17.392, 10.879, 7.373, 8.569, 7.990, 16.665 |
| Before, advised | TideFS FUSE | 10815.0 | 106.2060 | 499.867, 428.047, 488.304, 420.518, 343.708, 342.938, 335.619, 344.479 | 8194, 9569, 8388, 9740, 11917, 11944, 12204, 11890 | 172.855, 132.022, 160.048, 121.149, 91.263, 88.453, 83.919, 88.833 |
| Before, advised | OpenZFS | 87876.0 | 16.0030 | 47.213, 63.305, 76.764, 50.971, 46.025, 43.541, 41.156, 40.734 | 86756, 64703, 53359, 80360, 88996, 94072, 99525, 100554 | 10.578, 23.019, 28.743, 15.808, 19.127, 16.198, 8.310, 7.950 |
| After, warm | TideFS FUSE | 277570.0 | 2.4755 | 236.453, 222.572, 263.518, 228.633, 232.162, 254.982, 235.760, 247.334 | 277163, 294448, 248696, 286642, 282286, 257022, 277977, 264970 | 2.465, 2.412, 3.191, 2.425, 2.486, 2.507, 2.446, 3.737 |
| After, warm | OpenZFS | 119956.0 | 7.4720 | 553.178, 555.981, 542.593, 531.544, 550.450, 527.292, 550.128, 541.441 | 118472, 117875, 120783, 123294, 119059, 124288, 119129, 121040 | 8.158, 8.139, 8.032, 7.234, 7.621, 7.177, 7.290, 7.323 |
| After, advised | TideFS FUSE | 12094.5 | 84.7265 | 412.302, 344.834, 339.444, 336.638, 337.901, 328.543, 332.904, 341.857 | 9934, 11878, 12067, 12167, 12122, 12467, 12304, 11982 | 87.691, 86.348, 85.039, 83.483, 84.414, 81.778, 83.570, 87.307 |
| After, advised | OpenZFS | 105929.0 | 7.5750 | 38.778, 38.198, 38.675, 37.661, 39.928, 38.373, 39.718, 38.660 | 105627, 107231, 105908, 108760, 102584, 106742, 103128, 105950 | 7.542, 7.310, 7.637, 7.225, 8.217, 7.316, 7.872, 7.608 |
| Before, paired | TideFS FUSE | 11598.5 | 95.9225 | 405.790, 341.324, 339.034, 346.870, 416.509, 359.636, 446.645, 337.340 | 10094, 12000, 12081, 11808, 9834, 11389, 9171, 12142 | 119.441, 86.359, 86.226, 91.509, 125.044, 100.336, 204.639, 85.537 |
| After, paired | TideFS FUSE | 12116.0 | 86.5125 | 355.200, 319.841, 333.287, 339.969, 334.279, 349.527, 336.171, 360.582 | 11532, 12806, 12290, 12048, 12253, 11719, 12184, 11359 | 97.381, 79.989, 83.092, 85.793, 87.043, 94.328, 85.982, 93.922 |

### Inline read sender

The owner allocated a 16-byte sender box on each FUSE READ at
`tidefs/tidefs@666af2264`. Keeping the sender in the reply removed
4,096 allocations (65,536 bytes) in a batch of 4,096 hits. The reply
still owns its channel reference, including when another thread sends
it. A failed send consumes the sender. Dropping an unsent reply sends
`EIO` once.

Repeat the receive buffer allocation check with `-DTIDEFS_PROBE_BYTES=16`.
For a separate count of positive allocation sizes, replace that flag with
`-DTIDEFS_PROBE_BYTES=1 -DTIDEFS_PROBE_MINIMUM`. Both probes count the
whole owner process, including work outside the read handler. They count
successful glibc `malloc`, `calloc` and `realloc` calls.

| Window hits | 16 bytes before | 16 bytes after | All sizes before | All sizes after |
|---:|---:|---:|---:|---:|
| 64 | 64 | 0 | 64 | 0 |
| 1,024 | 1,024 | 0 | 1,024 | 0 |
| 4,096 | 4,103 | 7 | 4,190 | 94 |

Without the probes, repeat the non-root comparison and alternate two
owners as above. Paired throughput fell 0.5% and p95 fell 0.7%. These
runs show no clear speedup. In the separate advised runs the owner
reached 11.8% of OpenZFS throughput at 7.34 times its p95 latency.

| Build, case | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before, warm | TideFS FUSE | 271208.5 | 2.3875 | 241.938, 260.403, 258.453, 241.351, 242.819, 232.139, 224.850, 230.617 | 270879, 251672, 253571, 271538, 269896, 282314, 291466, 284177 | 2.411, 4.591, 4.443, 2.364, 2.733, 2.344, 2.330, 2.342 |
| Before, warm | OpenZFS | 111377.5 | 15.6230 | 581.720, 639.995, 614.680, 595.263, 563.612, 563.395, 568.746, 643.603 | 112659, 102401, 106618, 110096, 116279, 116323, 115229, 101827 | 14.964, 17.324, 17.581, 16.282, 11.835, 10.008, 13.099, 18.804 |
| Before, advised | TideFS FUSE | 12294.5 | 82.7175 | 333.246, 320.490, 331.396, 363.979, 327.879, 345.533, 336.137, 333.052 | 12291, 12780, 12360, 11253, 12492, 11854, 12186, 12298 | 85.154, 79.593, 82.278, 95.441, 82.718, 86.193, 82.717, 81.762 |
| Before, advised | OpenZFS | 101228.0 | 11.6035 | 41.595, 40.457, 48.592, 43.231, 40.469, 40.090, 40.278, 40.207 | 98474, 101243, 84294, 94746, 101213, 102171, 101692, 101873 | 17.987, 10.071, 20.059, 13.981, 13.136, 9.784, 9.712, 8.951 |
| After, warm | TideFS FUSE | 269276.0 | 2.8730 | 321.826, 268.132, 261.713, 243.284, 243.473, 234.727, 236.721, 237.298 | 203638, 244417, 250412, 269381, 269171, 279201, 276849, 276176 | 5.780, 3.113, 3.902, 2.633, 2.464, 2.404, 2.403, 4.269 |
| After, warm | OpenZFS | 110835.0 | 15.1730 | 651.258, 611.450, 566.789, 649.216, 566.860, 571.246, 654.936, 572.423 | 100630, 107181, 115627, 100946, 115612, 114725, 100065, 114489 | 16.272, 12.282, 10.704, 18.675, 14.608, 15.738, 19.171, 12.806 |
| After, advised | TideFS FUSE | 12023.5 | 87.1805 | 337.902, 383.131, 324.886, 343.494, 331.136, 343.832, 362.362, 337.751 | 12122, 10691, 12608, 11925, 12370, 11913, 11304, 12127 | 87.768, 180.543, 81.423, 93.823, 84.457, 88.974, 85.087, 86.593 |
| After, advised | OpenZFS | 101954.5 | 11.8790 | 39.287, 39.896, 38.158, 39.192, 42.325, 41.985, 40.631, 40.457 | 104259, 102666, 107343, 104512, 96775, 97560, 100809, 101243 | 10.155, 16.169, 8.200, 9.033, 13.860, 13.439, 10.319, 14.580 |
| Before, paired | TideFS FUSE | 12386.5 | 83.9270 | 325.647, 333.004, 417.796, 333.624, 328.397, 314.585, 318.481, 340.008 | 12578, 12300, 9804, 12277, 12473, 13020, 12861, 12047 | 81.155, 85.050, 193.449, 84.354, 83.500, 76.757, 78.612, 87.572 |
| After, paired | TideFS FUSE | 12320.5 | 83.3030 | 336.277, 336.275, 324.211, 336.879, 331.282, 320.137, 323.977, 333.627 | 12180, 12181, 12634, 12159, 12364, 12795, 12643, 12277 | 86.351, 90.178, 80.384, 85.413, 81.904, 79.316, 79.471, 84.702 |

### Measure writable read-cache invalidation

Run `writable-invalidation.py TIDEFSCTL SCRATCH` in the same
[private Linux runtime](#verify-on-linux-fuse). Each case warms 32
4 KiB read windows on a file and keeps the reader open. The writer
syncs without a write or overwrites eight bytes and syncs. The reader
then makes three passes, dropping the requested kernel page before
each read. Pool counters confirm that each request reached the owner.

Two runs on Linux 7.0.0-44 with `tidefs/tidefs@61400928bb` checked
12,288 reads across 64 writable imports, including warmup. Each run
checked both complete files again after read-only reimport. The table
reports owner windows after the write or sync, hits out of 32 on each
pass, and the median of the first-pass batch medians in each run.

| Operation | Windows retained | Hits by pass | First-pass median, runs 1 / 2 (µs) |
| --- | ---: | --- | ---: |
| Sync without a write | 32 | 32 / 32 / 32 | 336 / 309 |
| Overwrite another inode | 32 | 32 / 32 / 32 | 502 / 769 |
| Overwrite outside the hot ranges on the hot inode | 0 | 0 / 0 / 32 | 1,754 / 1,297 |
| Overwrite one hot range on the hot inode | 0 | 0 / 0 / 32 | 2,158 / 1,405 |

Both same-inode writes released the 131,268-byte cache charge. The
first pass missed all 32 reads without filling. The second pass
missed and filled all 32. The third hit all 32. The two controls
kept the charge and hit on every pass. Use the hit and charge counts
to assess the cost of invalidation; syscall timing varied widely on
this guest. The fixture does not change write coherence or establish
an advantage over another filesystem.

### Check a cached header and body after an overwrite

In the private Linux runtime, run `header-body-refresh.py CANDIDATE
SCRATCH --baseline BASELINE`. Repeat with `--reverse --candidate-first`
to read the body windows first and start each build pair with the
candidate. Each arm primes one 4 KiB header and eight 8 KiB body windows
on the local FUSE root, then checks the first owner reads after `fsync`.

A header overwrite, a body overwrite, a write crossing an uncached gap,
and a disjoint write each went from nine owner misses to nine hits.
Each return pass asked for 68 KiB. The crossing write copied only the
five cached header bytes and seven cached body bytes. The 69,828-byte
cache charge stayed in place instead of dropping to zero; refresh adds
no bytes to the existing charge. No-write sync hit on both builds.
A larger overlapping overwrite, an append, and a truncate still dropped
the entry on both builds. The fixture checks written bytes, EOF, and
the entire file after read-only reimport. It does not measure storage I/O
or latency.

### Measure owner-cache charge for zero-filled files

The live owner charged a 128 KiB hole the same as a 128 KiB dense file.
At the 16 MiB dataset limit, 16 arriving files displaced hot dense
files whether the arrivals contained holes, written zeros, or nonzero
bytes.

Run the fixture as root in the private mount namespace described above.
Use a disposable scratch directory and run both orders:

```sh
python3 -B validation/mounted-ram-admission/sparse-whole-file.py TIDEFSCTL SCRATCH
python3 -B validation/mounted-ram-admission/sparse-whole-file.py TIDEFSCTL SCRATCH --reverse
```

Each order uses one exported 256 MiB file-backed member. Start a fresh
read-only `noatime` FUSE owner for each arm. Read 63 or 127 dense files
three times, read 16 arriving files three times, return to the anchors
in a fixed shuffled order, then reread the arrivals. Each read is
128 KiB and uses per-file discard advice. Match the read count to the
owner's hits plus misses on each pass.

On Linux `7.0.0-44-generic` with `tidefs/tidefs@cb832aa971`, TideFS
reported zero `st_blocks` for truncate-created holes and 256 for written
zeros or dense data. `SEEK_DATA` returned `ENXIO` for both zero-valued
sets and zero for the dense set. The test records the allocation and
seek views separately; it does not infer cache admission from either.

| Dense anchors | Arrival misses by pass | Anchor return misses | Final arrival misses | Charge after third arrival pass |
| --- | ---: | ---: | ---: | ---: |
| 63 | 16 / 0 / 0 | 0 | 0 | 10,360,976 bytes |
| 127 | 16 / 16 / 0 | 49 | 0 | 16,657,680 bytes |

All three arrival types and both orders produced these results. With
63 anchors, the first pass admitted 2 MiB of arrival data with no
evictions. With 127, TideFS bypassed all 16 first-pass fills, then
admitted 2 MiB and evicted 16 files on the second pass. Another 49
misses on the anchor return each requested 128 KiB. No sibling grants
occurred. This test measures retained charge and owner misses, not
resident process memory, storage transfers, or latency.

Across 12 workload mounts, all 5,328 exact reads, 192 EOF checks and
1,332 file checks after read-only reimport matched. Read-only imports
left the exported member unchanged within each run.

| Evidence | SHA-256 |
| --- | --- |
| Small set and holes first | `efcfcd7e3fe42cd17f34bc61bc008843b63c16c4a3835f8bbab08fb7162d7dc3` |
| Large set and dense files first | `54cac7efd78e772889450913e91965b935ce0daecf19b55cc6876527d716c714` |

### Compare compact whole-file zeros with ordinary retention

To compare the compact layout with ordinary retention, run both builds
against the same exported member in each order. The second command
reverses the size, arrival type and build order.

```sh
python3 -B validation/mounted-ram-admission/sparse-whole-file.py BEFORE SCRATCH --candidate AFTER
python3 -B validation/mounted-ram-admission/sparse-whole-file.py BEFORE SCRATCH --candidate AFTER --reverse --candidate-first
```

On Linux `7.0.0-44-generic`, compared with `tidefs/tidefs@6f8981df2c`:

| Workload | Owner misses after priming, before → after | Charge after third arrival pass, before → after |
| --- | ---: | ---: |
| 63 dense anchors, then holes or written zeros | 16 → 16 | 10,360,976 → 8,263,824 bytes |
| 127 dense anchors, then holes or written zeros | 81 → 16 | 16,657,680 → 16,658,704 bytes |
| 127 dense anchors, then holes and a dense continuation | 126 → 113 | 16,657,680 → 16,658,704 bytes |

With 127 anchors and only zero-valued arrivals, the compact form kept
all 143 files. It eliminated 16 second-pass misses on the arrivals and
49 misses on the anchor return (8,519,680 fewer requested miss bytes).
The extra 1,024 charged bytes were table growth. The compact files still
used slots. The dense and last-byte-nonzero controls matched stock, as
did the 256-slot control with 16 KiB files and no spare slot at arrival.

In the mixed continuation, the second pass over new dense files took
16 more misses. The dense anchor return took 29 fewer, and the final
hole return took 16 more. The first repeated hole pass took 16 fewer.
The totals above include all of those phases. These counts do not measure
latency, storage transfers or resident process memory.

Across 40 read-only workload mounts and four writable mutation mounts,
21,012 exact reads, 640 short reads crossing EOF, 652 EOF checks and
5,288 file checks after read-only reimport matched. The writable tests
covered a last-byte overwrite, truncate and keep-size hole punch. The
compact entry was dropped at each mutation before the next read. The
read-only workload arms left the exported member unchanged.

| Evidence | SHA-256 |
| --- | --- |
| Before build first | `06d6dde6c93728781f5ff9783c8211cdd905c566ddecfaf2c4a680e3a5c5d880` |
| Compact build first | `70019fd98dbfc94e46ebd641bd1d0d520a4de57b678f7e13f5bb6434d4ec2cf1` |

### Check compact zero retention after bounded overwrites

On the ordinary local Linux FUSE root mounted with `noatime`, a
successful in-file overwrite of at most 16 KiB can keep an already
resident compact zero entry. The owner checks the entire accepted
payload for zeros and revokes pending fills for that inode before
keeping the entry. The write still goes through the engine. Nonzero,
extending, and over-limit writes still discard the compact entry;
keep-size punch is unchanged. The retained entry keeps its original
charge and EOF. It does not increment the copied-byte refresh counters.

Use the release build before the change and a build with it. Run from
the checkout in the [private Linux FUSE runtime](#verify-on-linux-fuse),
with room for two 256 MiB files on memory-backed scratch:

```sh
python3 -B validation/mounted-ram-admission/zero-overwrite.py BEFORE AFTER SCRATCH
```

The fixture copies one sealed member before each writable mount, runs
both build orders, and verifies the files after a read-only reimport.
Each arm primes 63 or 127 dense files and 16 complete zero files, all
128 KiB. It rewrites the last 7 bytes, 4 KiB, 16 KiB, and 7 bytes of each
zero file in successive rounds, with `fsync` after each write. The
127-file run reads eight new dense files twice, then returns to the
shuffled original dense set, before the third zero-file reread. The
keep arm reads without file advice; the discard arm drops clean Linux
pages and checks that every sweep read reaches the owner. Separate
controls check a zero write into a dense file, a nonzero write into a
zero file, a one-byte extension, and a 16 KiB + 1 byte zero write.

On Linux `7.0.0-44-generic`, the two builds used the same source at
`tidefs/tidefs@de4fdeb4db` except for the compact overwrite change.
Both build orders agreed (counts per arm, after priming):

| Dense files primed | Linux file pages | Owner misses, before → after | Requested miss bytes avoided |
| --- | --- | ---: | ---: |
| 63 | Discarded | 64 → 0 | 8 MiB |
| 127 | Discarded | 113 → 65 | 6 MiB |
| 63 | Kept | 0 → 0 | 0 |
| 127 | Kept | 8 → 8 | 0 |

With 127 dense files and page discard, both builds missed on 16 reads
of new dense files and 33 reads on the dense return. The return still
evicted all 16 retained zero entries, so their next reads missed in
both builds. Evictions rose from 41 to 57, with the same 5,373,952
bytes evicted; the extra 16 entries had no payload. With buffered
pages kept, neither build probed the owner on a zero-file reread.
These counters measure owner work, not latency or device I/O.

All 7,288 full reads, 272 short reads, 272 EOF checks, and 1,920 file
checks after read-only reimport matched. The dense, nonzero, extending,
and over-limit controls agreed on both builds. The JSONL output SHA-256
is `c41034380bd2d49dda77acf11fd54ceb377d57189313bea42b1668d35757e5ba`.

### Measure backing reads avoided by compact whole-file zeros

Use a private scratch directory on an ext4 guest partition. Supply the
same two builds as in the compact whole-file comparison. Run cold and
warm, starting with each build in turn:

```sh
for mode in ext4-cold ext4-warm; do
    python3 -B validation/mounted-ram-admission/sparse-whole-file.py BEFORE SCRATCH --candidate AFTER --backing "$mode"
    python3 -B validation/mounted-ram-admission/sparse-whole-file.py BEFORE SCRATCH --candidate AFTER --backing "$mode" --reverse --candidate-first
done
```

This mode primes 127 dense files of 128 KiB against the 16 MiB dataset
cache limit. Before each measured pass, it changes only the disposable
256 MiB member's page residency and checks it with `mincore`: zero of
65,536 pages for cold or all 65,536 for warm. It still drops each FUSE
file's client pages before each read, and requires one owner probe per
read. `--arrival-kind written-zero` limits this run to one test pair.

The Linux `7.0.0-44-generic` runs used the compact layout from
`tidefs/tidefs@a103c6dcd7` against `tidefs/tidefs@6f8981df2c`. The owner
process's `read_bytes` and the guest partition's completed read bytes
agreed in every measured pass. The table covers the passes after priming.

| Arrival workload | Cold guest read bytes avoided, before first / compact first | Warm guest read bytes, before → after |
| --- | ---: | ---: |
| Holes | 6,787,072 / 6,770,688 | 0 → 0 |
| Written zeros | 6,782,976 / 6,778,880 | 0 → 0 |
| Dense | 0 / 0 | 0 → 0 |
| Last-byte nonzero | 0 / 0 | 0 → 0 |
| Holes, then another dense set | 1,789,952 / 1,773,568 | 0 → 0 |

In each zero-only workload, the 49 misses on the dense return accounted
for 6,692,864–6,709,248 cold guest bytes before the change and zero after.
The rest of the savings came from the second pass over the zero files.
In the mixed continuation, the second new dense pass cost about 2.08 MiB
more and the last hole reread cost 76 KiB more. The anchor return more
than offset those additional reads. Backing warmth changed neither the
owner activity nor residency for a given build and workload. These
counters do not measure host-device transfers or latency.

The 40 workload mounts passed 23,136 exact sweep reads (7,896 in 216
measured passes), 640 short reads crossing EOF and 640 EOF checks. On
separate read-only reimports, all 5,848 file checks passed. The exported
member stayed byte-identical across the arms in each run.

| Evidence | SHA-256 |
| --- | --- |
| Cold, before first | `ba5e23e32503ec7629b2caeb5a05118195f2ba707fd848a00cd0975b1e31e937` |
| Cold, compact first | `54fb0dea5a4e98ce567a82d02c3af17b89f124ada551e1b7fdd3955e53d46e54` |
| Warm, before first | `46bc0f8a0e1bc36c341d612dc85c07c09c17287be932eafa37e7d881dbe32f3f` |
| Warm, compact first | `a869a0162b871f96d207773bd262278c5a8ff796ce106eb746a3c63c9800ced1` |

See the [mounted OpenZFS and CephFS comparison](../owner-cache-scan/README.md#compare-repeated-zero-file-reads-across-mounted-filesystems)
for the same zero-only workload at the cache layer.

### Measure backing reads and admission after an overwrite

With room in the dataset, refresh avoided both nine-read window
miss passes without delaying fills for other files. At the limit,
the refreshed entry saved the first pass, but the four competing
files needed a second pass to enter the cache.

Run `header-body-backing.py BASELINE CANDIDATE SCRATCH` in the same
[private Linux runtime](#verify-on-linux-fuse), with `SCRATCH` on guest
ext4. Compare the owner cache from `tidefs/tidefs@5a6162f958` with
`tidefs/tidefs@84ffc03c40`. Use `--anchors 119` and `--anchors 123`
with each of `--backing ext4-cold` and `--backing ext4-warm`. Run the
123-anchor cold case with `--arrivals-first` too. Repeat each case with
`--candidate-first` to reverse the build order.

Each pair starts both builds from copies of one exported 256 MiB Pool
member. Prime a 4 KiB header, eight sparse 64 KiB windows and the
specified number of complete 128 KiB files to two chances under the
16 MiB dataset limit. Overwrite nine bytes in one body window and
`fsync`. Read the windows, make three passes over four new 128 KiB
files, then revisit the original complete files in shuffled order,
the new files, and the windows. The `--arrivals-first` control skips
the immediate window return. All buffered requests ask the FUSE
kernel page cache to discard the target range; the fixture checks the
owner received every measured read. It also checks EOF and all files
in the test workload after read-only reimport.

Before each measured pass, sync only the disposable backing member.
For `ext4-cold`, request a discard and check that none of its 65,536
pages remain resident. For `ext4-warm`, read the entire member and
check that all pages are resident. Collect the owner's
`/proc/PID/io` read bytes and the guest partition's read bytes during
each pass. Both counters can include background I/O; neither measures
physical device traffic at the host.

On Linux 7.0.0-44, all 10,896 reads on 20 writable imports,
20 EOF checks, and 2,528 file checks after read-only reimport matched.
Refresh kept 528,392 charged bytes that eviction released. The first
owner read pass after commit went from nine misses to nine hits in
each tested layout and build order. On cold backing, guest partition
reads in that pass fell from 1.03–2.66 MiB to 0–32 KiB.

| Workload | Change in bytes requested on owner misses, all measured passes | Change in guest partition reads, cold backing |
| --- | ---: | ---: |
| 119 original files, 639,720 bytes free | −1,056,768 B | −2.22 and −3.08 MiB |
| 123 original files, 115,432 bytes free | −4,096 B | −1.50 and +1.96 MiB |
| 123 original files, competing reads first | +524,288 B | +2.21 and +2.86 MiB |

With 123 original files, the first competitor pass bypassed four
fills on the refresh build. The second pass evicted the refreshed
entry and admitted all four files; the baseline admitted them on
the first pass. Return reads of the complete files hit on both
builds, and both missed the final window pass. When competing reads
came first, nothing used the refreshed entry before eviction.

Warm backing reproduced the admission behavior with zero bytes in
both backing counters throughout the measured passes. Cold passes
with only owner hits sometimes still recorded backing reads. The
cold totals include that traffic and don't isolate the extra I/O
from the delayed fills. These runs didn't measure latency.

### Check packed cache retention after hole punch

TideFS still evicts packed entries after a hole punch. In the trial,
updating the cached bytes in place saved nine immediate misses, but
delayed other fills when those files arrived first near the cache limit.
The existing whole-file refresh is unchanged.

Use the [overwrite replay](#measure-backing-reads-and-admission-after-an-overwrite)
with `--punch` and a baseline that reports `invalidated_bytes`
(`tidefs/tidefs@9c41109f8e` cache code). The trial extends the existing
local Linux FUSE root path for successful, bounded `PUNCH_HOLE | KEEP_SIZE`
requests. It zeroes the overlap with each cached window and preserves
the entry's charge and replacement state. It doesn't change the engine
punch or the writeback path.

Use `--punch body --backing ext4-cold` with 119 and 123 anchors, and
repeat the 123-anchor case with `--arrivals-first`. For the warm controls,
use 119 anchors and `--punch header-edge`, `--punch gap`, or `--punch wide`.
For each case, repeat with `--candidate-first`. The fixture first checks
that punching through a read-only descriptor fails with `EBADF` without
changing the entry. Then it punches through a writable descriptor,
syncs, and checks the owner counters and returned bytes.

| Cold body punch | Immediate window misses, stock → trial | Extra 128 KiB misses on second entrant pass | Change in bytes requested on owner misses, all measured passes |
| --- | ---: | ---: | ---: |
| 119 anchors, windows first | 9 → 0 | 0 | −1,056,768 B |
| 123 anchors, windows first | 9 → 0 | 4 | −4,096 B |
| 123 anchors, entrants first | Not run | 4 | +524,288 B |

The nine-byte body punch kept 528,392 charged bytes that eviction
released. With 123 anchors, the trial bypassed all four fills on the
first entrant pass, then evicted the packed entry on the second pass.
Both builds missed the final window pass. When the entrants arrived
first, the trial never served a hit from the refreshed entry. With
119 anchors, the trial also saved all nine misses on the final pass.

The header-edge punch zeroed five cached bytes, and the gap punch
changed none. Both kept the packed entry. The 16 KiB plus one byte
punch exceeded the bound and both builds evicted it. On Linux 7.0.0-44,
all 12,980 mounted reads, 24 EOF checks and 3,008 file checks after
read-only reimport matched. Cache activity and residency reproduced
across both build orders; in the near-limit cases, total cold guest
partition reads moved in opposite directions between orders. Cold
passes with only owner hits could still record backing reads. The
miss-byte totals describe requests to the owner, not device traffic
or latency.

### Check what follows a partial packed eviction

Keeping a header and one 64 KiB window from a packed victim saved two
owner misses in the near-cap overwrite replay. A later 96 KiB refill
made those savings a net loss, so the trial did not change the default.

Start with the [123-file warm-backing replay](#measure-backing-reads-and-admission-after-an-overwrite)
on the local FUSE root. Compare `tidefs/tidefs@84ffc03c40` with a trial
that changes only the first victim after the normal scan check. When
the packed queue head is the next victim and existing charge covers
the incoming file and both kept windows, retain the header and the
most recently used body window at the head with no chances. Use both
window orders and reverse the build order independently.

In the repeated-arrival replay, both builds bypassed the first four
fills and admitted all four files on the next pass. The trial dropped
458,760 bytes and kept 69,632; the baseline dropped 528,392 bytes. The
return pass went from nine misses to seven without affecting the
complete-file returns. The trial had 49,904 bytes free after those
returns; the baseline had 119,536 bytes free.

To exercise that difference, read an uncached 96 KiB complete file
three times after the window return. Then revisit the original 123
complete files in the same shuffled order and read the entrant and
window sets again. The baseline admitted the 96 KiB file without an
eviction. The trial evicted a 128 KiB file to admit it. That caused six
extra 128 KiB misses when revisiting the original files: 700 KiB more
requested on owner misses in total after subtracting the 68 KiB
saved on the window return. The one-pass scan control matched the
baseline. With no window reads after the overwrite, the trial kept
the two windows without saving any misses.

The paired runs covered 40 writable imports on Linux 7.0.0-44 with
warm ext4 backing. All 24,216 mounted reads, 40 EOF checks, and 5,160
file checks after read-only reimport matched. These results measure
cache behavior, not latency or physical-device I/O.

### Check packed window retention after an overwrite

Run `writable-retain.py BASELINE CANDIDATE SCRATCH --rounds 4` in the
[private Linux runtime](#verify-on-linux-fuse). The test rotates the
build and case order on the same Pool. It compares a no-write sync,
a write to a sibling inode, a disjoint or overlapping overwrite on the
hot inode, sparse growth, append, and truncate. Every warmup and timed
read checks the exact bytes. The test also checks the changed bytes,
EOF on size changes, and both files after read-only reimport.

Two runs on Linux 7.0.0-44 compared the candidate with
`tidefs/tidefs@e3585032cf`. The runs checked 21,504 window reads across
112 writable imports, including warmup. After a disjoint overwrite,
the previous build hit 0, 0, and 32 windows over the three passes;
the candidate hit all 32 on every pass without changing the existing
131,268-byte charge. Both builds kept the windows in the no-write
and sibling controls and evicted them in the other four mutation cases.

This table reports medians of first-pass batch latencies in microseconds
for each run. The Pool counters show the saved work; the guest timings
vary too much for a general latency claim.

| Operation | Baseline p50, runs 1 / 2 | Candidate p50, runs 1 / 2 | Baseline p95, runs 1 / 2 | Candidate p95, runs 1 / 2 |
| --- | ---: | ---: | ---: | ---: |
| Sync without a write | 717 / 2,574 | 1,165 / 1,488 | 25,509 / 17,321 | 6,017 / 30,046 |
| Disjoint overwrite | 4,181 / 7,956 | 779 / 2,509 | 118,809 / 122,219 | 9,772 / 64,227 |
| Overlapping overwrite | 2,443 / 4,537 | 9,655 / 2,978 | 39,269 / 120,235 | 143,818 / 106,134 |

### Count owner reads after repeated overlapping writes

Run `writable-overlap-demand.py TIDEFSCTL SCRATCH` in the same
[private Linux runtime](#verify-on-linux-fuse). Each case warms 32
4 KiB owner windows and leaves both descriptors open. Four successive
same-size writes each touch one or four of the original windows. After
each sync, two exact read passes sample the touched and untouched
ranges separately. The test compares normal buffered reads with reads
that request a kernel page discard before each `pread`.

Two runs on Linux 7.0.0-44 with the adapter from
`tidefs/tidefs@dfcf417d99` verified 8,192 post-write reads across 32
writable imports. Each run checked the whole file after reimport. The
table counts owner-cache misses across both runs.

| Buffered reader | Windows touched per write | Misses on touched windows | Misses on untouched windows |
| --- | ---: | ---: | ---: |
| Without discard advice | 1 | 0 | 0 |
| Without discard advice | 4 | 0 | 0 |
| With discard advice | 1 | 64 | 1,984 |
| With discard advice | 4 | 256 | 1,792 |

The first write evicted all 32 owner windows in every case. Without
page-discard advice, none of the 4,096 measured reads reached the
owner cache and the table stayed empty after later writes. With
advice, both passes missed and the second rebuilt the full cluster
before the next write. These counts describe the fixture's demand,
not the hit rate of a selective-eviction implementation. The open,
kernel-resident case does not justify adding work to the write path.
Reopen or memory-pressure workloads may behave differently.

### Count owner reads on writable reader reopens

Run `writable-overlap-demand.py TIDEFSCTL SCRATCH --reader-reopen`.
The writer stays open while the reader reopens for every warmup and
post-write pass. The reader does not request kernel page discards.
Each case starts with 32 warm owner windows and repeats one operation
four times: sync without a write, a disjoint overwrite, or an overwrite
that touches one or four of the original windows.

Two runs on Linux 7.0.0-44 with the adapter from
`tidefs/tidefs@dfcf417d99` verified 8,192 post-operation reads across
32 writable imports. Both runs also checked the whole file after
read-only reimport. All post-operation reads reached the owner cache.

| Operation | Owner hits | Misses on touched windows | Misses on untouched windows |
| --- | ---: | ---: | ---: |
| Sync without a write | 2,048 | 0 | 0 |
| Disjoint overwrite | 2,048 | 0 | 0 |
| One-window overwrite | 0 | 64 | 1,984 |
| Four-window overwrite | 0 | 256 | 1,792 |

Reopen preserved the resident owner copy in both controls. After each
overlapping overwrite, the first pass missed and the second rebuilt
the cluster. These runs show repeat demand without forced discards;
they do not measure an alternative write path or another filesystem.

### Check in-place refresh on writable reopens

Run `writable-refresh.py BASELINE CANDIDATE SCRATCH` in the same
[private Linux runtime](#verify-on-linux-fuse). The test rotates the
build and case order on one Pool. In each writable import, it warms
32 windows, keeps the writer open, and checks two exact read passes
before the next of four repeated writes. The reader either reopens for
each pass or stays open. It does not request kernel page discards.

Two runs on Linux 7.0.0-44 compared the candidate with
`tidefs/tidefs@84e370ee5a`. Across 72 writable imports, both builds
returned the expected bytes for 18,432 post-write reads and the full
file after read-only reimport. In each run, the candidate turned all
1,536 misses after small overlapping writes on reader reopens into
hits, including the windows the writes changed. Each retained entry
kept its 131,268-byte charge. The larger overlap and growth controls
still evicted the entry. No measured reads on a held reader probed the
owner cache on either build. The candidate kept the governed charge
on that control, even though its reads gained no hits.

The table reports the median `pwrite` and `fsync` syscall latencies in
microseconds on the held-reader controls for each run. These controls
measure the cost without measuring a read-cache benefit. Timing on this
guest varies. The eight-byte candidate write median was higher in
both runs, the four-window write median changed direction, and the
sync medians were lower in both held-reader controls. These syscall
timings do not isolate cache refresh cost.

| Operation | Baseline write, runs 1 / 2 | Candidate write, runs 1 / 2 | Baseline sync, runs 1 / 2 | Candidate sync, runs 1 / 2 |
| --- | ---: | ---: | ---: | ---: |
| Eight-byte overwrite | 10,206 / 8,843 | 24,488 / 12,927 | 289,663 / 279,862 | 237,884 / 211,869 |
| Four-window overwrite | 4,248 / 45,992 | 8,285 / 13,477 | 240,198 / 324,308 | 192,629 / 269,981 |

### Check pressure on refreshed writable windows

Run `writable-refresh-pressure.py TIDEFSCTL SCRATCH` in the same
[private Linux runtime](#verify-on-linux-fuse). The test reserves two
slots and mounts two writable Pools. In each Pool it warms 32 windows,
overwrites eight bytes, and verifies all 32 windows on a reader reopen.
It then holds the descriptors open while filling one dataset with exact
96 KiB reads. It compares the Pool and root dataset samples and checks
that text status agrees with JSON on retained residency.

Four checks across two runs on Linux 7.0.0-44 used the adapter from
`tidefs/tidefs@4b73db8572`. On the 170th file, the pressured Pool trimmed
its cluster from 32 windows to two. The trim released 122,888 bytes: 30
4 KiB windows and the eight-byte bitmap. Total retention remained below
the 16 MiB dataset limit. The held reader returned exact bytes without
probing the owner cache. A new reader hit the two retained windows,
including the refreshed bytes, and missed on the other 30.

The second Pool's charge and activity did not change during pressure.
Its reader reopened and hit all 32 windows. Exporting the pressured Pool
released only its reservation. Both files matched after read-only
reimport. This tests each Pool's own reservation and replacement policy;
it does not exercise host-wide kernel memory pressure.

### Count packed window refresh work

Run `window-refresh-stats.py TIDEFSCTL SCRATCH` in the same
[private Linux runtime](#verify-on-linux-fuse). It compares the Pool
and root dataset refresh counters in text and JSON on two writable
Pools. The first Pool keeps eight resident windows, separated by
uncached pages. Sync alone and a disjoint write both leave the counters
at zero. An eight-byte overwrite then counts one refresh and eight
copied bytes. A second write spans an uncached page and counts one
refresh and 11 copied bytes, for totals of two and 19.

A larger overlap evicts the entry without counting a refresh. The
first Pool keeps its activity after unmount, and reimport resets the
counters. The second Pool's counts stay at zero. The test checks exact
cached data after the small writes and both files after reimport.

### Check complete file refresh after an overwrite

Run `complete-cache-refresh.py BASELINE CANDIDATE SCRATCH` in the same
[private Linux runtime](#verify-on-linux-fuse). The fixture rotates the
build and case order on one Pool. It warms a complete 64 KiB copy, keeps
the writer open during the overwrite case, and checks exact bytes and
EOF on two buffered reader reopens after each operation. It does not
request kernel page discard.

Two matched runs on Linux `7.0.0-44-generic` used baseline
`tidefs/tidefs@baf69ebf11`. Across 32 writable imports, both builds
returned the expected bytes for 112 post-operation reads and all 32
full files after read-only reimport. The candidate turned all 16
first-reopen misses after small overwrites into hits, including writes
ending at EOF. It copied eight bytes each time without changing the
cache charge. Pool and root dataset text and JSON agreed on the counts.
A write over 16 KiB, append, and truncate still evicted the entry.

The median first `pread` after a small overwrite was 1.59 / 1.77 ms
for the baseline and 0.64 / 0.80 ms for the candidate, in run
order. The sample is small and excludes open, close, and sync. The
repeatable result is one less owner miss and fill per small overwrite
in this workload, not a general latency bound.

### Check read-cache sample coverage

Run `read-cache-sampling.py TIDEFSCTL SCRATCH` in the same
[private Linux runtime](#verify-on-linux-fuse). The script compares text
and JSON on a reserved Pool from its first empty root sample through a
child attach, a read, detach, and reimport. It also checks a second Pool
that can read but has no host cache reservation. Its mount still reports
coverage and zero retained bytes. The focused owner test covers an
unavailable table and a missing retired sample. Both withhold lifetime
activity. A missed retirement alone does not hide live gauges.

### Check GETATTR reply-cache sample coverage

`read-cache-sampling.py` compares `mounted_inode_cache.getattr_sampling`
with the `GETATTR sampling` line in text status. It checks the reserved
Pool with its root and child mounted, after each detach, and after
reimport. Detach preserves the activity counts, not table entries or
charges. A second Pool without a host cache reservation reports its
own coverage. At each step, the activity-only poll must agree with the
GETATTR counters and coverage in full status without including its
residency or inode ARC fields. Compare `mounted_inode_cache.getattr_residency`
and the `GETATTR residency` line with the live gauges in the combined report.
The script holds a file open while detaching each path, then samples the
Pool before and after closing the file and retiring the mount. This puts
any GETATTR requests during path detach in the first sample. The counts
must match exactly across retirement, while table bytes drop.

On Linux `7.0.0-44-generic`, a six-second pause before child detach made
the previous check fail with one expired miss and one fill. The revised
check passed with the same pause on builds `tidefs/tidefs@b9e7496cbb` and
`tidefs/tidefs@768fa7c883`. Both builds kept the new counts across child
and root retirement as GETATTR table bytes dropped from 1,064 to 532 to
zero. Subtracting one fill from the observed child retirement sample made
the new equality fail.

The focused owner test supplies a missing live sample and missing
retirement activity separately. Either withholds the combined
`getattr` report. The live gauges remain available if only retirement
is missing. Neither condition hides payload statistics.

### Reopen a retained snapshot

Run `fixed-snapshot-reopen.py TIDEFSCTL SCRATCH MODE` in the same
[private Linux runtime](#verify-on-linux-fuse). It creates two snapshots
of one sparse file, then exports the older view from the offline member.
Each buffered reopen checks the exact file, holes, and EOF. The export
refuses a writer and a competing snapshot mount on that Pool. After
unmount, the newer snapshot and the live import must return the changed,
shorter file.

On Linux 6.8.0-147, run with `before --reads 64 --trace` against
`tidefs/tidefs@92d430e1d`, then `retained --reads 64 --trace` with the
page-retaining build. The owner handled 64 FUSE `READ` requests on the
baseline and zero on the candidate. Untraced 256-reopen batches ran
before, after, after, before. The per-batch median latencies were
1.288, 0.679, 0.698, and 1.250 ms. The median of batch p95s went from
1.637 to 0.830 ms. The measurement includes `open`, `fstat`, both
`pread` calls, and close. It does not measure writable imports or
compare another filesystem.

### Reuse completed directory listings

Use `fixed-listing.py` in the same [private Linux runtime](#verify-on-linux-fuse).
It creates and exports a disposable Pool, then mounts it read-only and
reads a 512-entry directory through EOF. Small `getdents64` buffers check
names, inode numbers, types, and cookies across a rewind and a seek on a
fresh descriptor. Warm a separate mode-0700 directory as root and verify
that another user still gets `EACCES`. The script also checks a writable
rename and its result on a fresh read-only import.

Run `fixed-listing.py TIDEFSCTL SCRATCH before --reads 16 --trace` with
`tidefs/tidefs@a060ef55f`, and use `retained` instead of `before` with the
build that enables listing retention. On Linux 6.8.0-147, the baseline
owner handled 256 `READDIR` and 16 `READDIRPLUS` requests. The candidate
handled none. Both owners handled 16 `OPENDIR` and 16 `RELEASEDIR` requests.

Run without `--trace` and with `--reads 64` for timing. In before, after,
after, before order, the median listing latency for each batch was
4.23, 0.55, 0.64, and 3.47 ms. The median of batch p95s went from
5.89 to 0.91 ms. This measures repeated listings on one fixed Linux
import. It does not measure a writable directory, ordinary file reads,
or performance against another filesystem.

### Reuse fixed attributes on warm reopens

With Linux `6.8.0-147-generic`, a trace counted two `GETATTR` requests
instead of 6,178 across 2,056 cached open and close cycles. Both builds
sent all 2,056 `OPEN` and `RELEASE` requests. The writable reimport
still sent 19 `GETATTR` requests, 19 flushes and 18 reads on both builds.

Use the release CLI at `tidefs/tidefs@5964a9558` and with attribute
reuse, with the [local reopen fixture](#read-only-local-reopens).

1. Run `warm-reads.py --reopen fixed-stat-before` and `--reopen fixed-stat`
   respectively. Both check Linux's `ro,noatime` flags, exact bytes and
   timestamps, refusal of a second caller's open, and mode, size and
   data after a writable reimport. Of 64 warm checks, 64 reached the
   old owner and none reached the new one. `stat --cached=never` reached
   both owners. An `fstat` after the five-second expiry reached each
   owner once. The writable control kept all write and sync checks.
2. Trace `--reopen kernel` separately from timing, as in the
   [clean close procedure](#clean-close-on-a-fixed-local-import).
   Compare `GETATTR` (opcode 3), including setup and all four batches.
3. For the paired check, keep separate read-only Pools with identical
   files mounted on both TideFS builds. Alternate build order over
   eight pairs of 512 reopens after warmup. Then run `--reopen kernel`
   alongside OpenZFS `2.2.2-0ubuntu9.5`, in build order before, after,
   after, before, four batches per invocation. Both builds served every
   timed read from Linux with no new owner payload reads.

In the paired TideFS runs, median throughput rose from 1,768 to
5,085.5 reopens/s and median batch p95 fell from 835 to 351 µs. Runs
alongside OpenZFS varied and did not show a speedup: TideFS went from
1,824.5 to 1,779 reopens/s and p95 worsened from 793 to 1,892 µs.
OpenZFS alongside the new build reached 13,196.5 reopens/s at 117 µs
p95. The paired improvement does not establish a general speedup or
parity with OpenZFS.

| Series | Build | Filesystem | Median reopens/s | Median p95 µs | Reopens/s per batch | p95 µs per batch |
|---|---|---|---:|---:|---|---|
| Paired TideFS | Before | TideFS FUSE | 1,768.0 | 835.0 | 2121, 1885, 1344, 1651, 2023, 1938, 1267, 1107 | 766.382, 856.563, 1325.633, 892.566, 750.352, 757.727, 813.367, 1491.739 |
| Paired TideFS | After | TideFS FUSE | 5,085.5 | 350.9 | 5227, 5213, 1638, 4178, 5294, 5202, 3784, 4969 | 275.317, 363.760, 751.718, 340.723, 264.154, 291.162, 671.141, 361.065 |
| Alongside OpenZFS | Before | TideFS FUSE | 1,824.5 | 793.4 | 1190, 2149, 2253, 2027, 1205, 1747, 1696, 1902 | 729.757, 664.511, 645.335, 725.886, 1314.441, 923.265, 1002.089, 856.962 |
| Alongside OpenZFS | Before | OpenZFS | 15,232.5 | 101.4 | 18202, 20478, 20250, 21318, 7151, 8959, 11291, 12263 | 97.013, 73.915, 64.824, 69.846, 202.723, 206.581, 116.428, 105.803 |
| Alongside OpenZFS | After | TideFS FUSE | 1,779.0 | 1,892.0 | 5161, 2022, 2953, 1590, 1045, 365, 1282, 1968 | 377.856, 1137.596, 798.620, 1893.715, 2626.656, 8846.535, 2401.008, 1890.368 |
| Alongside OpenZFS | After | OpenZFS | 13,196.5 | 117.5 | 9825, 10313, 15217, 16041, 9641, 11176, 17832, 16521 | 122.630, 144.148, 110.725, 112.315, 128.785, 128.621, 80.182, 106.386 |

### Clean close on a fixed local import

Linux skipped 2,056 synchronous `FLUSH` requests on 2,056 cached file
opens and still sent 2,056 final `RELEASE` requests. With both TideFS
builds mounted together, the new build ran faster in eight of eight
pairs. Median throughput rose 20.6%, from 2,542 to 3,066.5 reopens/s.
Median batch p95 fell from 482 to 429 µs.

The comparison alongside OpenZFS gave mixed results. The new build
lost the first series and won the reverse series. One baseline batch
took 41.65 seconds. Across all 16 batches per build, including that
stall, the median rose from 2,328 to 2,374 reopens/s and median p95
worsened from 539 to 554 µs. OpenZFS alongside the new build reached
21,850.5 reopens/s and 72.5 µs. TideFS reached 10.9% of that rate and
took 7.6 times as long at p95. Neither build needed another owner
payload read during timing. The callback reduction is clear, but the
size of the wall-time gain is uncertain.

Use the [read-only reopen procedure](#read-only-local-reopens) on x86-64
Linux `6.8.0-147-generic`, with OpenZFS `2.2.2-0ubuntu9.5`. Build the
release CLI at `tidefs/tidefs@f267c41c9` with the unused import removed
as in `tidefs/tidefs@d3b2618dc`, then add the clean close change.

1. Run `warm-reads.py --reopen clean` with the usual CLI and scratch
   arguments. Use build order before, after, after, before. Each invocation
   alternates filesystem order over four batches of 512 reopens.
2. For the paired check, keep separate read-only Pools with identical
   files mounted on both TideFS builds. Warm each with eight reopens,
   then alternate build order for eight pairs of `reopen_batch(path, 512)`.
   Check bytes, owner read counts, inode number, atime and ctime as in
   the comparison with OpenZFS. Repeat step 1 with build order reversed.
3. Outside the timers, trace `--reopen kernel` on each build with
   `strace -f -qq -xx -s8 -e trace=read -P /dev/fuse -o TRACE`. Use a
   separate output file for each build. Count the opcode in bytes 4–7
   of each request, grouping by `INIT` (26). Count resumed reads too.

The table includes eight warmups and 2,048 measured opens on the first
read-only mount. Both writable controls kept all 19 flushes. They
checked the overwritten bytes and shorter EOF after truncation and on
another read-only import.

| Mount | OPEN (14) | FLUSH (25), before → after | RELEASE (18) | READ (15) |
|---|---:|---:|---:|---:|
| Read-only | 2056 | 2056 → 0 | 2056 | 1 |
| Writable | 19 | 19 → 19 | 19 | 18 |
| Read-only after truncate | 2 | 2 → 0 | 2 | 1 |

Before timing, `--reopen clean` checks lock lifetimes. A second process
saw the reader's record lock until the reader closed a duplicate. A
separate direct reader couldn't take an exclusive `flock` until the last
duplicate closed. Both builds returned `EROFS` on explicit read-only
`fsync`. This check doesn't establish writable or cross-mount locking.

| Series | Build | Filesystem | Median reopens/s | Median p95 µs | Batch ms | Reopens/s per batch | p95 µs per batch |
|---|---|---|---:|---:|---|---|---|
| First | Before | TideFS FUSE | 2195.0 | 618.0725 | 219.511, 518.095, 393.673, 41652.368, 222.374, 238.327, 228.337, 224.684 | 2332, 988, 1301, 12, 2302, 2148, 2242, 2279 | 545.463, 1737.694, 1205.902, 304698.790, 634.529, 571.387, 560.757, 601.616 |
| First | Before | OpenZFS | 22919.5 | 66.9195 | 25.090, 23.650, 28.037, 24.282, 21.022, 19.503, 20.272, 21.166 | 20406, 21649, 18262, 21086, 24356, 26252, 25257, 24190 | 80.857, 87.342, 85.091, 71.358, 55.920, 51.442, 48.154, 62.481 |
| First | After | TideFS FUSE | 1452.5 | 1188.7475 | 1535.145, 517.048, 506.047, 598.519, 238.295, 229.020, 228.491, 270.537 | 334, 990, 1012, 855, 2149, 2236, 2241, 1893 | 4701.275, 1628.481, 1868.863, 2382.653, 622.072, 612.167, 584.565, 749.014 |
| First | After | OpenZFS | 19901.5 | 80.3735 | 48.423, 44.385, 29.413, 25.694, 22.666, 21.540, 25.760, 24.251 | 10574, 11535, 17407, 19927, 22589, 23770, 19876, 21112 | 115.207, 117.443, 80.298, 80.449, 66.600, 58.224, 92.547, 78.458 |
| Reverse | Before | TideFS FUSE | 2569.5 | 481.3540 | 209.886, 220.332, 194.045, 197.495, 185.875, 198.815, 213.609, 199.686 | 2439, 2324, 2639, 2592, 2755, 2575, 2397, 2564 | 532.562, 518.642, 488.677, 470.875, 463.370, 485.024, 477.684, 474.935 |
| Reverse | Before | OpenZFS | 22427.0 | 63.0310 | 25.233, 23.131, 21.836, 19.431, 24.338, 25.529, 22.535, 21.454 | 20291, 22134, 23448, 26350, 21037, 20056, 22720, 23865 | 72.371, 66.629, 58.945, 48.213, 69.262, 85.460, 59.433, 54.067 |
| Reverse | After | TideFS FUSE | 3087.0 | 424.3135 | 166.986, 164.750, 159.461, 182.355, 148.263, 167.138, 156.821, 204.203 | 3066, 3108, 3211, 2808, 3453, 3063, 3265, 2507 | 422.981, 425.646, 348.780, 454.066, 324.150, 457.665, 385.611, 523.177 |
| Reverse | After | OpenZFS | 23194.5 | 58.0800 | 58.067, 25.426, 22.336, 21.022, 21.045, 20.425, 22.103, 22.045 | 8817, 20137, 22923, 24355, 24329, 25067, 23164, 23225 | 245.099, 89.616, 57.887, 56.686, 57.416, 50.355, 58.273, 64.000 |
| Paired | Before | TideFS FUSE | 2542.0 | 481.9920 | 200.124, 394.856, 211.107, 201.945, 175.540, 200.828, 188.652, 213.942 | 2558, 1297, 2425, 2535, 2917, 2549, 2714, 2393 | 477.074, 866.281, 543.207, 486.910, 385.288, 467.524, 441.221, 529.946 |
| Paired | After | TideFS FUSE | 3066.5 | 428.6830 | 185.610, 260.067, 180.800, 148.036, 156.335, 154.816, 159.914, 174.663 | 2758, 1969, 2832, 3459, 3275, 3307, 3202, 2931 | 438.132, 1195.701, 488.870, 331.242, 357.133, 359.342, 419.234, 462.611 |

### Close beside 8,192 unrelated readers

With readers on another file, TideFS used a median of 80 ms of owner
CPU per 512 warm reopens, down from 140 ms. The local engine can now
rule out orphan cleanup without searching those readers. Median throughput
rose from 1,854.5 to 2,194 reopens/s, or 10.3% of the paired OpenZFS
rate. Median batch p95 fell from 763 to 610 µs.

Repeat the [live reader comparison](#reopen-with-8192-live-readers)
with `warm-reads.py --reopen unrelated`. This holds readers on a separate
4 KiB file and checks that its inode differs from the timed file. Use
release builds at `tidefs/tidefs@b2d67c0f1` and with the release change,
in that order, then reverse the order. Repeat with `--reopen held` to
keep the same number of readers on the timed file. Each group of four
batches alternates which filesystem runs first. Neither TideFS build
needed another owner payload read during the timed batches.

The CPU column counts user and system time across the TideFS foreground
owner's threads. Sample `/proc/<pid>/stat` outside the timed loop, before
and after each batch. Each tick was 10 ms. With readers on the same
file, the median rose from 85 to 90 ms and the total fell from 720 to
700 ms. Those differences and the spread in wall times don't establish
a benefit for that case. The separate `run.py --replacement last-close`
check read the unlinked file from cache through its remaining handle.
The final close invalidated the entry once and left zero bytes charged.

| Readers on | Build | Filesystem | Median reopens/s | Median p95 µs | Owner CPU ms per batch | Reopens/s per batch | p95 µs per batch |
|---|---|---|---:|---:|---|---|---|
| Other file | Before | TideFS | 1854.5 | 763.4400 | 270, 200, 200, 120, 130, 130, 120, 150 | 1022, 1259, 1355, 1997, 1967, 1839, 2028, 1870 | 1422.051, 1111.502, 955.805, 605.786, 667.795, 743.047, 613.644, 783.833 |
| Other file | Before | OpenZFS | 22588.5 | 63.5945 | n/a | 19840, 18774, 10151, 9481, 25970, 25999, 25337, 26448 | 71.889, 88.811, 126.930, 173.987, 48.417, 48.999, 55.300, 51.949 |
| Other file | After | TideFS | 2194.0 | 609.5310 | 120, 100, 70, 60, 70, 80, 80, 100 | 1613, 1815, 2541, 2772, 2812, 2190, 2198, 1911 | 874.413, 829.866, 474.334, 399.834, 412.238, 612.517, 606.545, 735.761 |
| Other file | After | OpenZFS | 21236.5 | 75.1815 | n/a | 19858, 22757, 24640, 25965, 20358, 22115, 15238, 20229 | 81.159, 62.151, 58.302, 52.902, 80.795, 70.092, 112.128, 80.271 |
| Same file | Before | TideFS | 2113.0 | 608.8940 | 100, 110, 110, 80, 80, 90, 70, 80 | 2028, 1721, 1988, 2079, 2314, 2479, 2603, 2147 | 754.704, 972.440, 695.550, 638.327, 532.411, 501.164, 440.257, 579.461 |
| Same file | Before | OpenZFS | 21555.0 | 69.2910 | n/a | 23792, 25045, 19318, 15697, 17910, 19013, 23995, 25373 | 59.915, 54.101, 83.774, 109.086, 79.449, 78.667, 57.295, 54.545 |
| Same file | After | TideFS | 2365.5 | 589.2280 | 120, 90, 80, 90, 90, 90, 60, 80 | 1700, 2379, 2394, 2165, 2158, 2455, 2725, 2352 | 837.798, 579.993, 604.170, 598.463, 671.207, 564.509, 445.624, 523.580 |
| Same file | After | OpenZFS | 25534.5 | 53.9155 | n/a | 23237, 25406, 25663, 26950, 12838, 20461, 27277, 28423 | 62.902, 59.514, 48.317, 46.068, 108.102, 74.603, 47.015, 45.187 |

### Reopen with 8,192 live readers

With 8,192 handles open on the same file, the median rose from 1,417
to 2,188.5 reopens/s on TideFS. The median batch p95 fell from 920 to
572 µs. Linux served the data without another owner read on both builds.
The adapter no longer scans the handle table to choose the page cache
flags on a read-only import. Batch rates varied on both filesystems,
so the size of the gain is uncertain. TideFS reached 10.2% of the
paired OpenZFS throughput and took 7.9 times as long at p95.

Follow the [read-only reopen procedure](#read-only-local-reopens) on
Linux `6.8.0-147-generic` with OpenZFS `2.2.2-0ubuntu9.5`. Set
`ulimit -Sn 32768`. Run `warm-reads.py` with `--reopen held` on the
release CLI at `tidefs/tidefs@db8571b47`, then with the conditional
writer check. Reverse the build order for the next four batches. After
eight warmups, open the file 8,192 times on each mount before timing
512 open, read and close cycles per batch. Leave those readers open
through the last batch. Check the bytes, inode number, atime and ctime.
The writable control checked owner reads, overwrite and truncation.

| Build | Filesystem | Median reopens/s | Median p95 µs | Batch ms, runs 1–8 | Reopens/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS | 1417.0 | 919.6730 | 722.208, 370.672, 465.817, 2771.064, 310.751, 302.995, 352.357, 300.522 | 709, 1381, 1099, 185, 1648, 1690, 1453, 1704 | 3030.574, 973.676, 1308.356, 18664.969, 800.798, 730.206, 865.670, 756.312 |
| Before | OpenZFS | 22134.5 | 69.6215 | 26.176, 24.390, 50.624, 47.246, 21.996, 19.526, 20.690, 20.257 | 19560, 20992, 10114, 10837, 23277, 26222, 24746, 25276 | 106.326, 82.818, 132.519, 125.281, 56.425, 50.213, 53.571, 53.464 |
| After | TideFS | 2188.5 | 572.1490 | 257.882, 300.539, 221.237, 241.234, 218.322, 227.013, 532.756, 225.973 | 1985, 1704, 2314, 2122, 2345, 2255, 961, 2266 | 666.339, 784.445, 562.269, 576.764, 538.821, 560.599, 1361.740, 567.534 |
| After | OpenZFS | 21442.0 | 72.5160 | 24.140, 20.453, 23.281, 22.962, 23.856, 23.902, 27.921, 26.248 | 21210, 25033, 21992, 22298, 21463, 21421, 18337, 19506 | 67.413, 67.960, 63.756, 69.821, 75.211, 78.455, 90.594, 92.539 |

### Reply allocations on warm reopens

The owner made six fewer allocations per warm reopen. Median throughput
changed little: 2,961 to 2,964.5 reopens/s alongside OpenZFS and 2,917
to 2,955.5 in the paired TideFS runs. Neither build needed another owner
data read during the timed batches.

Repeat the [read-only reopen comparison](#read-only-local-reopens) with
`warm-reads.py --reopen kernel` at `tidefs/tidefs@073c919c3` and on the
new build. Reverse build order for the second set. For the paired check,
keep both owners mounted and alternate which runs first for eight batches
of 512 reopens. Check file contents, inode number, access time and change
time on both builds.

For a separate allocation check, use the [sender probe](#inline-read-sender)
on the owner and warm the file with eight reopens. Count 16-byte requests
and all positive allocation requests in separate runs. Allow 100 ms before
and after each batch for deferred releases. Keep status calls outside the
count. Tracing 64 reopens on each build showed 192 `GETATTR` requests and
64 each of `OPEN`, `FLUSH` and `RELEASE`. Both builds kept the same inode
and access time.

| Reopens | 16 bytes before | 16 bytes after | All before | All after |
|---:|---:|---:|---:|---:|
| 64 | 384 | 0 | 768 | 384 |
| 512 | 3,072 | 0 | 6,144 | 3,072 |
| 1,024 | 6,144 | 0 | 12,288 | 6,144 |

| Build | Filesystem | Total ms | Median reopens/s | Median p95 µs | Batch ms, runs 1–8 | Reopens/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---:|---|---|---|
| Before | TideFS FUSE | 1395.369 | 2961.0 | 368.3785 | 165.288, 169.439, 185.639, 168.680, 181.459, 179.028, 174.369, 171.465 | 3098, 3022, 2758, 3035, 2822, 2860, 2936, 2986 | 349.687, 364.064, 459.144, 357.575, 389.852, 379.107, 372.693, 361.745 |
| Before | OpenZFS | 140.310 | 29207.5 | 48.4425 | 17.731, 16.194, 18.651, 18.675, 18.030, 16.903, 17.333, 16.793 | 28876, 31617, 27451, 27417, 28397, 30290, 29539, 30489 | 51.076, 41.378, 52.184, 48.469, 52.190, 42.018, 48.416, 44.855 |
| Before | TideFS paired | 1445.785 | 2917.0 | 375.9100 | 193.362, 173.636, 199.034, 171.403, 182.624, 174.618, 174.712, 176.397 | 2648, 2949, 2572, 2987, 2804, 2932, 2931, 2903 | 457.817, 355.075, 463.548, 363.998, 393.593, 375.496, 373.449, 376.324 |
| After | TideFS FUSE | 1387.997 | 2964.5 | 367.8655 | 172.288, 173.152, 161.023, 163.791, 174.960, 176.721, 196.131, 169.930 | 2972, 2957, 3180, 3126, 2926, 2897, 2611, 3013 | 365.416, 364.965, 333.863, 345.296, 375.524, 370.315, 457.717, 383.179 |
| After | OpenZFS | 158.975 | 27706.0 | 56.7545 | 17.957, 16.373, 17.172, 16.580, 28.403, 22.661, 20.794, 19.034 | 28513, 31271, 29816, 30880, 18026, 22594, 24622, 26899 | 55.543, 41.317, 47.162, 42.640, 148.417, 75.540, 65.177, 57.966 |
| After | TideFS paired | 1398.165 | 2955.5 | 365.8085 | 179.188, 171.839, 184.135, 183.493, 173.248, 173.232, 166.942, 166.087 | 2857, 2980, 2781, 2790, 2955, 2956, 3067, 3083 | 389.069, 363.342, 389.180, 381.748, 365.242, 366.375, 349.223, 342.791 |

### Read-only local reopens

An explicit read-only local import can keep warm Linux pages across
buffered reopens. In eight batches of 512 reopens, the number of FUSE
data reads fell from 4,096 to zero. Median throughput rose 30.6% and
p95 latency fell 33.0%. The full open, read and close still took much
longer than on OpenZFS. Linux may evict pages under pressure. Reads that
stay in Linux do not count as hits in `mounted_read_cache.activity`.

Use the same disposable guest and private runtime as the warm read
comparison. With the current `warm-reads.py`, pass `--reopen owner` for
the release build at `tidefs/tidefs@58d6966bc` and `--reopen kernel` for
the new build. Repeat in reverse order. Both filesystems import their
own member read-only. Run as root. After eight warmups, alternate the
filesystem order for four batches. Each iteration opens the file, advises
random access, reads 4 KiB at page 23, closes the file and checks the
bytes. The batch timer includes the checks. The latency timer stops at
close. The script compares the owner's hit and miss deltas outside the
timers. Run without memory pressure so the warm page stays resident.

The writable control still saw eight owner reads for eight reopens. It
checked the overwritten page, then the shorter file after truncation and
again after a fresh read-only import. These tests do not cover clustered
mounts or concurrent changes to the underlying device.

| Build | Filesystem | Median reopens/s | Median p95 µs | Batch ms, runs 1–8 | Reopens/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 1894.5 | 644.6720 | 275.523, 265.100, 263.142, 283.873, 300.828, 296.480, 261.820, 252.047 | 1858, 1931, 1946, 1804, 1702, 1727, 1956, 2031 | 650.190, 639.154, 562.825, 691.005, 764.932, 1092.938, 551.696, 523.492 |
| Before | OpenZFS | 27849.5 | 49.3600 | 19.130, 20.571, 19.476, 18.887, 17.262, 16.065, 17.908, 17.608 | 26765, 24889, 26289, 27109, 29661, 31871, 28590, 29078 | 47.841, 63.925, 53.212, 46.509, 50.879, 42.245, 54.181, 45.630 |
| After | TideFS FUSE | 2474.0 | 431.8205 | 208.323, 206.672, 207.207, 208.922, 233.832, 200.929, 203.669, 200.469 | 2458, 2477, 2471, 2451, 2190, 2548, 2514, 2554 | 436.470, 425.312, 444.337, 431.210, 562.651, 406.982, 426.456, 432.431 |
| After | OpenZFS | 28816.5 | 51.5300 | 20.816, 17.569, 18.919, 17.971, 18.122, 16.701, 17.417, 16.313 | 24597, 29142, 27062, 28491, 28252, 30657, 29397, 31386 | 60.150, 51.679, 53.696, 52.031, 51.381, 45.059, 50.085, 42.505 |

### File-open permission metadata

For [read-only local reopens](#read-only-local-reopens), run `warm-reads.py`
with `--reopen metadata-before` at `tidefs/tidefs@fe18892d0` and
`--reopen metadata` on the new build. Reverse build order on the second
run. After warmup, count inode hits plus misses over 64 reopens outside
the timed batches. The count fell from 192 to 128 in both runs. The
owner checked permission and the engine checked the target kind on each
open. Linux served the data from its page cache in both builds.

Across eight batches of 512 reopens, total time fell from 1,698 to
1,621 ms, but median throughput fell from 2,628 to 2,555.5 reopens/s.
These timings show no clear speedup.

| Build | Filesystem | Median reopens/s | Median p95 µs | Batch ms, runs 1–8 | Reopens/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 2628.0 | 461.5775 | 173.996, 191.621, 194.030, 185.665, 195.668, 245.852, 266.612, 244.930 | 2943, 2672, 2639, 2758, 2617, 2083, 1920, 2090 | 378.969, 451.640, 437.182, 422.450, 471.515, 646.452, 902.295, 679.561 |
| Before | OpenZFS | 25612.0 | 58.1760 | 17.553, 16.995, 21.411, 19.812, 26.012, 22.908, 20.173, 18.925 | 29169, 30126, 23913, 25843, 19683, 22350, 25381, 27054 | 50.364, 44.368, 69.345, 63.471, 92.447, 80.540, 52.881, 49.635 |
| After | TideFS FUSE | 2555.5 | 510.2580 | 192.423, 242.348, 205.015, 201.914, 182.762, 199.794, 200.929, 195.770 | 2661, 2113, 2497, 2536, 2801, 2563, 2548, 2615 | 517.826, 862.851, 574.615, 529.717, 437.828, 452.074, 484.860, 502.690 |
| After | OpenZFS | 25082.0 | 59.3820 | 20.617, 19.677, 20.288, 19.868, 24.533, 22.696, 20.539, 19.332 | 24834, 26020, 25236, 25770, 20870, 22559, 24928, 26485 | 54.688, 56.935, 65.033, 61.829, 64.680, 65.381, 51.864, 55.601 |

### Counting GETATTR replies

With `warm-reads.py --reopen getattr`, 64 warm fstats added 64 hits to
`mounted_inode_cache.getattr.activity` and no probes to the inode ARC.
Text and JSON agreed: 68 hits including setup, two misses, two fills,
two entries and 532 table bytes. Use `--reopen attrs` for the build at
`tidefs/tidefs@0eb3977d5`. Repeat the [read-only local comparison](#read-only-local-reopens)
in reverse order. Both builds served all 4,096 warm reopens from Linux.
The short runs don't establish a throughput gain or a latency penalty.

Run `run.py --separate-pools` to check that activity on one Pool leaves
the other Pool's attribute sample unchanged. With `--joined-root-credit
released-ro`, unmounting the root dropped the table from three entries
and 532 bytes to zero. Pool status kept the 18 hits, three misses and
three fills. The child retained its inode charge and served the same
bytes before and after the root mounted again.

| Build | Filesystem | Median reopens/s | Median p95 µs | Batch ms, runs 1–8 | Reopens/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 2782.0 | 392.2785 | 188.726, 181.600, 171.317, 178.483, 186.521, 179.245, 188.573, 199.963 | 2713, 2819, 2989, 2869, 2745, 2856, 2715, 2560 | 394.936, 387.359, 374.122, 371.457, 427.650, 389.621, 396.260, 460.039 |
| Before | OpenZFS | 28031.5 | 46.5600 | 19.120, 20.263, 18.351, 17.769, 17.762, 16.838, 24.445, 18.180 | 26778, 25268, 27900, 28815, 28825, 30408, 20945, 28163 | 48.935, 54.264, 46.599, 44.850, 45.976, 45.257, 59.910, 46.521 |
| After | TideFS FUSE | 2890.0 | 396.0860 | 173.485, 174.881, 177.915, 168.459, 185.709, 176.453, 199.098, 204.777 | 2951, 2928, 2878, 3039, 2757, 2902, 2572, 2500 | 374.617, 371.529, 383.384, 365.249, 468.426, 408.788, 611.716, 472.706 |
| After | OpenZFS | 26187.0 | 51.7540 | 19.064, 17.940, 19.098, 20.286, 18.971, 20.916, 20.523, 20.028 | 26857, 28540, 26809, 25238, 26988, 24479, 24947, 25565 | 50.620, 47.146, 48.321, 53.301, 52.888, 63.369, 50.379, 58.087 |

### Read-only owner attribute reuse

On a fixed read-only local import, 64 warm `fstat` calls on one open
file went from 64 engine inode probes to zero in both trial orders.
The inode number, size, access time and change time stayed the same.
The owner now answers from the attribute table. A separate trace of
64 warm reopens still showed 192 `GETATTR` requests, 64 each of `OPEN`,
`FLUSH` and `RELEASE`, and no `READ` requests.

Repeat the [read-only local comparison](#read-only-local-reopens) with
`--reopen attrs-before` at `tidefs/tidefs@510fdff27` and `--reopen attrs`
on the new build, then reverse the order. The script compares the sum of
`mounted_inode_cache.activity.hits` and `misses` before and after the
64 calls. Keep the table funded and run the calls within the profile's
attribute lifetime. The timed reopen batches follow this check. Both
builds served 4,096 warm reopens without another owner data read. The
small change in throughput was comparable to the variation on OpenZFS.

| Build | Filesystem | Median reopens/s | Median p95 µs | Batch ms, runs 1–8 | Reopens/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 2760.0 | 412.5165 | 209.242, 195.974, 201.473, 188.362, 182.730, 176.478, 177.365, 181.121 | 2447, 2613, 2541, 2718, 2802, 2901, 2887, 2827 | 464.986, 456.464, 463.317, 428.104, 386.313, 374.535, 368.654, 396.929 |
| Before | OpenZFS | 26942.5 | 53.8865 | 22.009, 25.285, 19.291, 19.581, 18.724, 17.304, 18.239, 17.483 | 23264, 20249, 26540, 26148, 27345, 29588, 28072, 29286 | 64.254, 68.453, 56.660, 52.282, 54.260, 46.457, 53.513, 49.152 |
| After | TideFS FUSE | 2859.0 | 377.9980 | 188.450, 170.736, 178.705, 174.305, 229.155, 199.667, 179.445, 178.508 | 2717, 2999, 2865, 2937, 2234, 2564, 2853, 2868 | 393.593, 359.511, 370.577, 360.694, 471.930, 479.686, 378.210, 377.786 |
| After | OpenZFS | 27795.5 | 55.1165 | 19.198, 17.444, 18.319, 17.472, 18.522, 19.094, 19.194, 17.862 | 26670, 29352, 27949, 29304, 27642, 26815, 26675, 28664 | 55.242, 51.777, 50.814, 48.272, 55.893, 60.604, 58.646, 54.991 |

### Read-only name reuse

Repeat the read-only local comparison with `--reopen kernel` for both
`tidefs/tidefs@10a2bd216` and the new build. The harness checks the inode
number, access time and change time after each batch. Both builds served
4,096 warm reopens without another owner data read.

For a separate trace, warm one page eight times, attach `strace` to the
owner with `-f -yy -xx -s 8 -e trace=read`, then run 64 more reopens.
Count the opcode in bytes 4–7 of each request read from `/dev/fuse`.
Linux sent 64 `LOOKUP` requests before the change and none after. Both
builds received 192 `GETATTR` requests and 64 each of `OPEN`, `FLUSH`
and `RELEASE`. This preserves fresh attributes and per-close lock cleanup.

The OpenZFS median varied from 16,478 to 28,428 reopens/s between sets.
To compare TideFS builds over shorter intervals, keep two read-only
owners mounted with separate Pool budgets. Warm each eight times and
alternate the order of the 512-reopen batches over eight pairs. The new
build finished faster in six pairs. Median throughput rose from 1,707 to
1,941 reopens/s, but one batch fell to 189. The trace establishes one
fewer round trip per warm reopen within the name lifetime. The timing
spread limits estimates of the speedup.

| Build | Filesystem | Median reopens/s | Median p95 µs | Batch ms, runs 1–8 | Reopens/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 1853.0 | 652.4985 | 214.534, 221.050, 242.718, 243.704, 480.735, 416.482, 319.017, 347.499 | 2387, 2316, 2109, 2101, 1065, 1229, 1605, 1473 | 448.374, 480.551, 540.595, 550.870, 1230.264, 1145.609, 754.127, 946.367 |
| Before | OpenZFS | 16478.0 | 89.6380 | 19.934, 28.432, 19.472, 19.071, 46.610, 41.551, 35.427, 34.252 | 25684, 18008, 26294, 26847, 10985, 12322, 14452, 14948 | 57.856, 80.899, 55.030, 54.018, 144.707, 146.110, 106.741, 98.377 |
| After | TideFS FUSE | 2735.0 | 405.1590 | 204.965, 187.434, 180.634, 173.657, 186.977, 221.637, 192.992, 184.595 | 2498, 2732, 2834, 2948, 2738, 2310, 2653, 2774 | 503.044, 387.703, 375.035, 396.191, 411.506, 633.788, 451.816, 398.812 |
| After | OpenZFS | 28428.0 | 49.5550 | 18.034, 16.571, 17.987, 16.377, 18.829, 17.890, 19.017, 18.696 | 28391, 30896, 28465, 31264, 27192, 28619, 26923, 27386 | 49.391, 43.321, 51.413, 43.235, 53.833, 53.360, 49.582, 49.528 |
| Before | TideFS paired | 1707.0 | 871.1000 | 258.620, 231.328, 231.856, 253.169, 388.822, 674.619, 594.430, 357.016 | 1980, 2213, 2208, 2022, 1317, 759, 861, 1434 | 680.530, 542.664, 539.278, 768.998, 973.202, 1996.689, 1618.958, 1012.957 |
| After | TideFS paired | 1941.0 | 711.6415 | 197.489, 202.855, 217.329, 198.286, 613.969, 505.754, 2708.507, 335.486 | 2593, 2524, 2356, 2582, 834, 1012, 189, 1526 | 451.213, 557.661, 556.368, 499.107, 1557.230, 1487.747, 11239.008, 865.622 |

### Three interior windows

A reader cycled through pages 23, 37 and 61 of the same 2 MiB file.
At `tidefs/tidefs@b39bb9f39`, the owner missed all 3,072 timed reads.
With three windows it served all 3,072 from one cache entry. Median
throughput rose from 1,533 to 10,755.5 reads/s and p95 fell from 718 to
100 µs. OpenZFS reached 69,019.5 reads/s in the comparison with the new
build. The separate two-window control showed little change.

Run the current `warm-reads.py` in the same disposable guest and private
runtime. Pass `--cycle engine` for the previous release build and
`--cycle cache` for the new build. Repeat in reverse order. Both use
UID/GID 65534 for reads and advise `DONTNEED` on the requested page
before each read. After six warmup reads, run four batches of 384 reads
on each filesystem, alternating the order. The script checks exact bytes
and compares owner counters or OpenZFS ARC demand counters outside the
timers. It then overwrites part of the middle page, checks that the
owner released all three windows and verifies the file before and after
reimport. The two-window control alternates the same builds on separate
Pools as in the paired governor comparison.

The first three reads fill nothing. The next three pack the windows in
file order. These fills copy 4, 8 and 12 KiB into successive buffers,
including the retained ranges. The final buffer holds 12 KiB. The hint
and entry still take 32 bytes each on this guest. Each hit uses the
existing reply buffer. A third window requires new credit and two gaps
of at most 255 pages between consecutive starts. Otherwise the owner
can still replace one half of a compatible pair.

| Build, case | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before, three | TideFS FUSE | 1533.0 | 717.8865 | 254.112, 273.868, 276.090, 253.625, 241.604, 247.348, 245.782, 244.453 | 1511, 1402, 1391, 1514, 1589, 1552, 1562, 1571 | 731.383, 982.810, 899.992, 704.390, 679.508, 735.843, 680.306, 668.649 |
| Before, three | OpenZFS | 79083.5 | 19.8400 | 4.996, 3.977, 5.667, 3.972, 5.383, 4.946, 4.769, 4.139 | 76868, 96560, 67764, 96683, 71330, 77641, 80526, 92775 | 9.736, 11.202, 22.099, 10.527, 25.743, 20.277, 20.033, 19.647 |
| After, three | TideFS FUSE | 10755.5 | 99.7825 | 32.863, 37.979, 34.196, 34.464, 37.033, 33.204, 39.405, 42.084 | 11685, 10111, 11229, 11142, 10369, 11565, 9745, 9125 | 87.520, 110.210, 90.343, 94.352, 105.213, 93.796, 123.617, 122.038 |
| After, three | OpenZFS | 69019.5 | 21.3705 | 5.499, 4.485, 5.674, 5.630, 4.850, 4.497, 11.865, 9.816 | 69833, 85611, 67677, 68206, 79179, 85387, 32364, 39120 | 20.987, 20.779, 21.754, 29.847, 19.941, 20.333, 43.488, 34.441 |
| Before, two | TideFS paired | 10879.5 | 105.6030 | 351.584, 369.304, 376.636, 376.331, 376.655, 385.874, 397.088, 341.877 | 11650, 11091, 10875, 10884, 10875, 10615, 10315, 11981 | 93.587, 109.861, 108.139, 102.926, 103.067, 109.922, 120.098, 87.594 |
| After, two | TideFS paired | 10972.0 | 106.1770 | 393.826, 381.231, 362.107, 365.698, 386.932, 441.527, 364.345, 347.373 | 10401, 10744, 11312, 11200, 10586, 9277, 11242, 11791 | 122.567, 111.740, 98.401, 100.875, 110.461, 117.439, 101.893, 92.057 |

### Trimming a packed entry

With `run.py --replacement trim`, the owner kept all 126 whole files and
the two preferred pages of a 64-page entry. Use `--replacement trim-before`
with `tidefs/tidefs@e63a5904e` to see the previous choice: keep all 64
pages and evict the first whole file.

The reader fills pages 96–159, hits pages 155 and 99 and reads 125 files
of 128 KiB each. The 126th file puts the mount over 16 MiB once tables
are included. The new owner reports `window_trims=1`,
`window_trim_bytes=253960` and `evictions=0`. Dropping 62 pages and the
eight-byte bitmap pays for the 131,072-byte file, leaving 122,888 fewer
bytes charged than before the fill. The test compares the charges with
residency, checks Pool and dataset counters and reads both preferred
pages and the first and last files again. Page 123 misses on the new
build and hits on the old one. Both builds return the correct bytes
after reimport. This case checks the replacement decision, not latency.

### Different offsets across files

With a different offset in each of 32 files, the owner served all 2,048
warm reads from cached windows, up from zero. Median throughput rose
from 1,035.5 to 2,742.5 reopens/s. OpenZFS reached 18,254 reopens/s
alongside the new build.

Run the [32-file rotation](#grouping-read-summaries) with `--cycle rotate-offset-before`
at `tidefs/tidefs@80cf480cc` and `--cycle rotate-offset` on the new build.
Alternate 4 KiB and 64 KiB reads. Start at page `1 + (13 * i) % 32` for
file `i` and check distinct bytes for each page and file. Reverse build
order on the second run. After pass one, the owner held four detailed
histories and 28 more files in eight summary slots with no payload. After
pass two the same 28 summarized files fit in six slots. Both runs checked
the bytes after an overwrite and after read-only reimport.

| Build | Filesystem | Total ms | Warmup passes ms | Median reopens/s | Median p95 µs | Batch ms | Reopens/s | p95 µs |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 2112.048 | 41.942, 40.370, 40.646, 39.168 | 1035.5 | 1355.9745 | 242.931, 249.433, 249.645, 229.714, 250.378, 246.923, 247.664, 233.235 | 1054, 1026, 1025, 1114, 1022, 1037, 1034, 1098 | 1366.308, 1418.850, 1466.037, 1282.707, 1374.943, 1345.641, 1338.895, 1260.068 |
| Before | OpenZFS | 143.277 | 5.519, 1.618, 5.325, 1.600 | 17014.0 | 200.5070 | 16.155, 11.879, 15.030, 11.622, 23.552, 24.909, 15.062, 11.006 | 15846, 21551, 17032, 22028, 10870, 10278, 16996, 23260 | 213.730, 63.369, 201.533, 60.943, 249.814, 275.609, 199.481, 56.687 |
| After | TideFS FUSE | 895.464 | 34.742, 35.612, 42.665, 42.064 | 2742.5 | 538.0500 | 86.393, 93.332, 94.509, 99.073, 87.955, 89.175, 93.364, 96.580 | 2963, 2743, 2709, 2584, 2911, 2871, 2742, 2651 | 501.125, 517.873, 562.747, 560.285, 511.089, 523.416, 552.684, 559.352 |
| After | OpenZFS | 126.104 | 4.674, 1.591, 5.415, 1.597 | 18254.0 | 146.7695 | 16.365, 11.791, 17.071, 11.558, 16.116, 12.472, 16.018, 11.435 | 15643, 21711, 14996, 22150, 15885, 20526, 15982, 22388 | 228.633, 61.237, 251.372, 59.178, 235.757, 64.906, 242.060, 59.903 |

### Live read history

Run the [32-file rotation](#grouping-read-summaries) with `--cycle rotate-group`
at `tidefs/tidefs@cd8f95f03` and `--cycle rotate-group-history` on the new
build. The first pass showed four detailed histories and 28 files in two
of eight summary slots. There was no payload charge or dataset row. The
second pass charged the windows and showed the same history on the Pool
and dataset. Overwriting one body reduced the summary count to 27 files.
Reimport cleared all histories.

Both builds served 2,048 warm hits. Median throughput rose from 3,007.5
to 3,065.5 reopens/s, but total time including warmup rose from 809 to
850 ms. These timings exclude status requests and show no clear speedup.

| Build | Filesystem | Total ms | Warmup passes ms | Median reopens/s | Median p95 µs | Batch ms | Reopens/s | p95 µs |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 809.163 | 30.490, 31.737, 30.587, 30.432 | 3007.5 | 389.9670 | 84.254, 83.251, 83.813, 86.209, 90.519, 85.365, 84.878, 87.630 | 3038, 3075, 3054, 2970, 2828, 2999, 3016, 2921 | 390.303, 388.351, 374.436, 388.708, 595.827, 393.861, 389.642, 390.292 |
| Before | OpenZFS | 111.307 | 4.349, 1.483, 4.534, 1.482 | 20545.0 | 90.9945 | 13.992, 11.770, 13.237, 10.842, 14.149, 10.843, 13.258, 11.367 | 18297, 21751, 19339, 23611, 18093, 23609, 19309, 22521 | 145.685, 65.683, 116.306, 63.113, 195.773, 58.763, 140.630, 58.851 |
| After | TideFS FUSE | 849.844 | 30.788, 30.952, 31.751, 33.751 | 3065.5 | 406.0005 | 84.487, 132.494, 88.316, 90.747, 82.111, 81.053, 80.849, 82.546 | 3030, 1932, 2899, 2821, 3118, 3158, 3166, 3101 | 420.816, 448.165, 509.382, 400.543, 411.458, 363.973, 359.892, 378.545 |
| After | OpenZFS | 114.817 | 4.510, 1.647, 4.579, 1.497 | 20598.5 | 77.3150 | 15.051, 11.013, 15.163, 11.580, 14.510, 11.132, 13.411, 10.725 | 17009, 23246, 16883, 22108, 17643, 22997, 19089, 23869 | 213.679, 58.787, 198.477, 57.155, 193.963, 58.739, 95.843, 56.583 |

### Grouping read summaries

In the [round-robin test](#round-robin-reopens) with 32 files, the owner
served all 2,048 warm reads from cached windows, up from zero. The same
eight summary slots still cost 256 bytes per mount. Median throughput
rose from 1,209 to 2,961 reopens/s. OpenZFS reached 20,335.5 reopens/s
alongside the new build.

Run `warm-reads.py` with `--cycle rotate-group-before` at
`tidefs/tidefs@6a0e6bc89` and `--cycle rotate-group` on the new build.
Use two passes of 32 reopens, then four batches of 256. Reverse build
order on the second run. Neither build retained payload on the first
pass. The new build recorded 32 summary repeats on the second pass and
no replacements. Check all bytes after changing one body range and
after read-only reimport.

| Build | Filesystem | Total ms | Warmup passes ms | Median reopens/s | Median p95 µs | Batch ms | Reopens/s | p95 µs |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 1805.717 | 32.916, 28.470, 31.888, 29.909 | 1209.0 | 926.2315 | 202.004, 201.225, 209.613, 205.210, 213.999, 213.800, 219.839, 216.844 | 1267, 1272, 1221, 1248, 1196, 1197, 1164, 1181 | 895.213, 907.721, 964.382, 943.455, 909.008, 905.510, 1092.173, 1061.131 |
| Before | OpenZFS | 113.862 | 5.339, 1.441, 4.493, 1.544 | 21012.5 | 103.9690 | 14.286, 10.784, 15.030, 10.909, 13.507, 10.727, 14.706, 11.096 | 17919, 23739, 17033, 23467, 18953, 23865, 17407, 23072 | 184.064, 55.290, 213.982, 57.404, 148.900, 58.081, 199.831, 59.038 |
| After | TideFS FUSE | 850.351 | 48.711, 39.550, 34.780, 33.145 | 2961.0 | 386.8655 | 95.546, 85.756, 80.955, 80.981, 88.410, 89.612, 86.912, 85.991 | 2679, 2985, 3162, 3161, 2896, 2857, 2945, 2977 | 566.656, 391.157, 375.406, 378.239, 396.830, 509.760, 380.632, 382.574 |
| After | OpenZFS | 118.911 | 5.588, 2.091, 4.590, 1.557 | 20335.5 | 104.2525 | 14.988, 10.852, 13.881, 11.518, 17.958, 11.360, 13.879, 10.649 | 17081, 23591, 18442, 22226, 14255, 22536, 18445, 24039 | 242.436, 57.582, 166.593, 63.552, 288.374, 64.909, 143.596, 61.167 |

### Counting window summaries

Run the [twelve-file rotation](#round-robin-reopens) with `--cycle rotate`
at `tidefs/tidefs@938706da7` and `--cycle rotate-stats` at
`tidefs/tidefs@58fd9e399`. After timing, read one page from a thirteenth file. Check both JSON and
text for the Pool and the dataset. The second pass through twelve files
counted twelve `window_summary_repeats`. The thirteenth file raised
`window_summary_replacements` from zero to one. All residency gauges
stayed the same, with no evictions or window displacements.

After grouping, `rotate-stats` reports zero replacements. To exercise
replacement, use `--cycle rotate-distinct`. Each file requests a different
length and offset. The thirteenth file replaces one summary and no payload.

Both earlier builds served all 1,920 warm reads from the owner cache. Median
throughput fell 5.6% in this run. The counters change on misses, not
on the timed warm hits. These timings don't establish a cause.

| Build | Filesystem | Total ms | Warmup passes ms | Median reopens/s | Median p95 µs | Batch ms | Reopens/s | p95 µs |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 704.663 | 15.829, 14.648, 14.209, 11.699 | 2978.5 | 387.2600 | 85.460, 82.775, 88.408, 81.042, 77.369, 76.841, 80.096, 76.287 | 2808, 2899, 2715, 2961, 3102, 3123, 2996, 3146 | 430.680, 420.731, 437.362, 403.313, 355.939, 357.065, 371.207, 349.734 |
| Before | OpenZFS | 97.903 | 2.116, 0.938, 1.811, 0.617 | 20870.0 | 68.5915 | 12.610, 11.386, 13.163, 11.150, 11.835, 10.137, 11.616, 10.524 | 19032, 21079, 18234, 21525, 20279, 23675, 20661, 22805 | 77.883, 63.200, 79.505, 65.038, 72.584, 59.905, 72.145, 61.276 |
| After | TideFS FUSE | 732.634 | 14.183, 13.313, 13.350, 13.262 | 2812.0 | 426.7375 | 79.866, 76.476, 85.591, 90.065, 85.112, 83.619, 89.099, 88.696 | 3005, 3138, 2804, 2665, 2820, 2870, 2694, 2706 | 378.416, 354.072, 431.114, 456.304, 422.361, 395.524, 487.427, 445.117 |
| After | OpenZFS | 95.799 | 2.072, 0.558, 2.125, 0.844 | 21424.0 | 65.2260 | 11.076, 9.681, 11.552, 9.713, 13.173, 11.332, 12.932, 10.740 | 21668, 24792, 20776, 24709, 18219, 21180, 18558, 22345 | 75.555, 54.729, 68.439, 53.468, 83.373, 62.013, 82.516, 58.460 |

### Round-robin reopens

With twelve files, the owner served all 1,920 warm reads from the cache,
up from zero. Median throughput rose from 1,258 to 2,999.5 reopens/s.
Including both warmup passes in each run, TideFS took 693 ms instead
of 1,640 ms. OpenZFS took 91 ms alongside the new build.

Run `warm-reads.py` with `--cycle rotate-before` at
`tidefs/tidefs@b81bd0409` and `--cycle rotate` on the new build. Use
`rotate-five-before` and `rotate-five` for five files. Each 256 KiB file
has distinct contents. On a writable `noatime` mount, open each file in
turn, request random access, read one range and close. Alternate files
with a 4 KiB header read and files with a 64 KiB read at offset 128 KiB.
Allow both filesystems to keep kernel pages.

The first pass retained no owner payload. The new build retained each
window on the second pass. Time four batches of 240 reopens after these
passes. Repeat the twelve-file case in reverse build order. Overwrite
three bytes in one body range, check the other windows remain resident
and verify all ranges before and after read-only reimport.

| Files | Build | Filesystem | Total ms | Warmup passes ms | Median reopens/s | Median p95 µs | Batch ms | Reopens/s | p95 µs |
|---:|---|---|---:|---|---:|---:|---|---|---|
| 12 | Before | TideFS FUSE | 1640.134 | 12.325, 9.941, 12.072, 10.374 | 1258.0 | 858.3105 | 246.502, 189.133, 186.826, 215.014, 184.327, 188.561, 192.450, 192.609 | 974, 1269, 1285, 1116, 1302, 1273, 1247, 1246 | 1824.425, 855.505, 830.877, 947.303, 818.505, 844.342, 861.116, 873.795 |
| 12 | Before | OpenZFS | 92.759 | 1.703, 0.594, 1.751, 0.515 | 21150.0 | 73.6200 | 11.451, 9.821, 11.716, 9.745, 12.131, 11.246, 11.974, 10.113 | 20960, 24438, 20486, 24628, 19784, 21340, 20043, 23733 | 74.611, 55.417, 76.810, 53.599, 111.913, 73.356, 73.884, 63.828 |
| 12 | After | TideFS FUSE | 692.647 | 12.193, 10.897, 11.357, 10.592 | 2999.5 | 378.2225 | 81.536, 82.097, 75.731, 75.773, 87.873, 78.540, 90.448, 75.611 | 2943, 2923, 3169, 3167, 2731, 3056, 2653, 3174 | 379.912, 408.025, 352.344, 355.443, 454.403, 376.533, 721.715, 355.527 |
| 12 | After | OpenZFS | 91.041 | 1.800, 0.523, 1.731, 0.530 | 22499.5 | 67.3890 | 11.685, 10.582, 10.657, 9.908, 11.496, 10.677, 11.576, 9.877 | 20539, 22680, 22521, 24224, 20877, 22478, 20733, 24299 | 80.709, 67.047, 67.731, 56.113, 83.268, 57.032, 68.230, 56.265 |
| 5 | Before | TideFS FUSE | 806.605 | 7.337, 5.406 | 1219.5 | 878.3800 | 184.612, 209.539, 214.235, 185.476 | 1300, 1145, 1120, 1294 | 804.046, 933.462, 939.776, 823.298 |
| 5 | Before | OpenZFS | 43.031 | 0.809, 0.222 | 22968.5 | 62.0800 | 10.759, 10.341, 10.486, 10.412 | 22306, 23208, 22887, 23050 | 63.964, 60.196, 66.346, 59.158 |
| 5 | After | TideFS FUSE | 321.740 | 4.848, 4.971 | 3079.0 | 371.0410 | 80.953, 79.217, 76.720, 75.031 | 2965, 3030, 3128, 3199 | 386.121, 379.600, 362.482, 352.553 |
| 5 | After | OpenZFS | 41.867 | 0.515, 0.222 | 23281.0 | 62.6130 | 10.841, 9.656, 10.587, 10.045 | 22138, 24854, 22669, 23893 | 66.575, 59.405, 65.821, 55.429 |

### A header and eight larger reads

The owner served 2,304 of 2,304 warm reads from the cache, up from
256. The old build hit only the header and displaced a body window on
each of the other 2,048 reads. The new build held all nine windows in
one entry. Pool status showed 528,384 payload bytes, of which 524,288
belonged to the eight larger windows.

Repeat the [reopen comparison](#larger-reads-across-opens) using
`--cycle batch-group-before` at `tidefs/tidefs@209482eac` and
`--cycle batch-group` on the new build. Read a 4 KiB header before the
eight 64 KiB reads. Time two warmup cycles and four batches of 32 cycles.
Repeat in reverse build order. Check overwrite, truncate and reimport
as in the other reopen runs. `--cycle batch-group-reverse` checks the
new build with the body reads in descending order and the header last.

Median throughput rose from 152.5 to 701 cycles/s. The second set of
old-build runs slowed down on both filesystems. The slowest batch on
the new build still exceeded the fastest on the old build, but the
size of the gain depends on which runs you compare.

| Build | Filesystem | Total ms | Warmup cycles ms | Median cycles/s | Median p95 µs | Batch ms, runs 1–8 | Cycles/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 2217.051 | 8.483, 7.320, 14.668, 10.028 | 152.5 | 10810.7270 | 171.533, 170.219, 170.401, 170.861, 271.210, 447.796, 380.904, 393.627 | 187, 188, 188, 187, 118, 71, 84, 81 | 5545.315, 5494.504, 5461.803, 5475.693, 18158.134, 18485.825, 18775.689, 16076.139 |
| Before | OpenZFS | 107.552 | 7.281, 0.195, 10.549, 0.336 | 4472.0 | 293.9645 | 6.856, 6.262, 7.036, 6.281, 14.069, 7.279, 25.481, 15.928 | 4668, 5110, 4548, 5095, 2274, 4396, 1256, 2009 | 282.772, 249.810, 270.036, 243.159, 880.074, 305.157, 1365.428, 651.347 |
| After | TideFS FUSE | 403.574 | 7.303, 7.400, 7.526, 6.962 | 701.0 | 1611.1735 | 44.322, 47.331, 52.624, 42.814, 42.815, 44.211, 53.195, 47.070 | 722, 676, 608, 747, 747, 724, 602, 680 | 1635.402, 1774.690, 4458.789, 1412.948, 1586.945, 1385.521, 1646.184, 1548.509 |
| After | OpenZFS | 72.759 | 6.008, 0.215, 7.613, 0.272 | 4591.5 | 276.6015 | 8.559, 6.991, 7.685, 6.200, 6.861, 6.280, 9.127, 6.948 | 3739, 4577, 4164, 5161, 4664, 5095, 3506, 4606 | 291.233, 296.816, 255.036, 251.246, 277.697, 259.259, 304.910, 275.506 |

### A small header and a larger read

The owner served all 2,048 warm reads from the cache, up from zero.
Median throughput rose from 681.5 to 2,164 open–read–close cycles/s.
Including warmup, the two runs took 501 ms instead of 1,528 ms.
OpenZFS took 86 ms alongside the new build.

Repeat the [reopen comparison](#larger-reads-across-opens) using
`--cycle batch-mixed-before` at `tidefs/tidefs@5cbc3b46a` and
`--cycle batch-mixed` on the new build. Read a 4 KiB header and 64 KiB
at offset 128 KiB on each open. Time two warmup cycles and four batches
of 128 cycles. Repeat in reverse build order.

The first pass retained nothing. The second pass on the new build
retained two windows and 69,632 payload bytes. Only one window and
65,536 bytes counted toward the large-window gauges. Overwrite three
bytes starting at the last byte of the larger window. Check invalidation,
truncate and reimport as in the other reopen runs. `--cycle batch-reverse`
checks the same operations with the larger read first.

| Build | Filesystem | Total ms | Warmup cycles ms | Median cycles/s | Median p95 µs | Batch ms, runs 1–8 | Cycles/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 1528.082 | 8.116, 10.544, 5.701, 5.169 | 681.5 | 1649.0880 | 198.278, 172.366, 184.404, 179.305, 192.724, 191.240, 200.316, 179.918 | 646, 743, 694, 714, 664, 669, 639, 711 | 1902.846, 1417.977, 1712.173, 1564.339, 1847.467, 1589.114, 1709.062, 1486.747 |
| Before | OpenZFS | 82.737 | 9.859, 0.160, 5.228, 0.076 | 15277.0 | 84.5185 | 8.352, 7.781, 8.924, 7.791, 9.194, 8.406, 9.175, 7.792 | 15326, 16450, 14344, 16430, 13922, 15228, 13950, 16428 | 85.816, 80.571, 90.613, 83.968, 93.081, 82.125, 85.069, 79.498 |
| After | TideFS FUSE | 500.610 | 5.884, 3.693, 4.988, 5.764 | 2164.0 | 494.8465 | 59.320, 58.642, 68.613, 55.731, 58.994, 61.867, 57.426, 59.687 | 2158, 2183, 1866, 2297, 2170, 2069, 2229, 2145 | 494.339, 505.917, 634.306, 492.368, 464.969, 575.410, 469.605, 495.354 |
| After | OpenZFS | 86.444 | 3.774, 0.073, 6.130, 0.106 | 14514.5 | 90.2165 | 8.988, 8.264, 8.892, 8.115, 16.125, 9.571, 8.747, 7.660 | 14241, 15488, 14395, 15774, 7938, 13374, 14634, 16711 | 92.399, 85.606, 96.067, 83.268, 220.418, 110.877, 88.034, 76.316 |

### Counting larger read windows

Run `run.py --separate-pools` to compare a 64 KiB window with a whole
file of the same size. Text and JSON showed `large_windows=1` and
`large_window_bytes=65536` for the first Pool. Both fields were zero
on the second. With `--replacement trim`, 64 windows of 4 KiB each
also contributed zero, even with a bitmap in the same allocation.

Repeat the [reopen comparison](#larger-reads-across-opens) using
`--cycle batch` at `tidefs/tidefs@0d3e32a1e` and `--cycle batch-stats`
on the new build. After the second pass the owner reported eight large
windows, 524,288 payload bytes and 196 bytes of tables. Overwriting the
file cleared both large-window gauges. Both builds served all 2,048 warm
reads from the owner cache. Median throughput fell from 812.5 to 791.5
cycles/s. The comparison doesn't isolate a cause. The owner computes
the new gauges at status time, outside the timed cycles.

| Build | Filesystem | Total ms | Warmup cycles ms | Median cycles/s | Median p95 µs | Batch ms, runs 1–8 | Cycles/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 348.527 | 6.881, 6.283, 6.401, 6.479 | 812.5 | 1281.5365 | 38.884, 46.473, 40.866, 38.970, 40.238, 39.437, 39.330, 38.285 | 823, 689, 783, 821, 795, 811, 814, 836 | 1382.309, 2432.618, 1306.884, 1248.722, 1545.597, 1247.866, 1248.742, 1256.189 |
| Before | OpenZFS | 63.643 | 5.436, 0.201, 5.438, 0.226 | 4944.0 | 231.3655 | 7.449, 6.129, 7.282, 6.498, 6.571, 5.966, 6.447, 6.001 | 4296, 5221, 4395, 4925, 4870, 5363, 4963, 5332 | 227.953, 230.536, 247.958, 241.067, 228.266, 232.195, 228.733, 238.061 |
| After | TideFS FUSE | 357.501 | 6.142, 6.513, 6.542, 6.428 | 791.5 | 1314.5815 | 46.613, 46.260, 40.604, 39.583, 39.503, 37.967, 41.073, 40.272 | 687, 692, 788, 808, 810, 843, 779, 795 | 1483.077, 1477.187, 1320.892, 1283.624, 1467.097, 1209.468, 1279.166, 1308.271 |
| After | OpenZFS | 62.724 | 5.444, 0.208, 5.526, 0.209 | 5015.5 | 248.6120 | 6.469, 6.014, 6.733, 6.294, 6.552, 6.110, 7.199, 5.965 | 4946, 5321, 4752, 5085, 4884, 5238, 4445, 5365 | 252.077, 234.610, 311.866, 269.606, 222.217, 245.147, 272.647, 240.808 |

### Larger reads across opens

The owner served 2,048 of 2,048 warm 64 KiB reads from the cache, up
from zero. The median rate rose from 198 to 830 open–read–close cycles
per second. Including warmup, the two runs took 336 ms instead of
1,330 ms. OpenZFS took 62 ms alongside the new build.

Use the same writable local mounts as the warm read comparison. Run
`warm-reads.py --cycle batch-before` at `tidefs/tidefs@56962a0a8` and
`--cycle batch` on the new build. Repeat in reverse build order. As
root, open the file for reading, set `POSIX_FADV_RANDOM`, read and check
eight ranges starting at offsets 64 KiB through 512 KiB, then close it.
Don't drop pages. Time two warmup cycles and four batches of 32 cycles.
The first cycle retained no data. The new build kept eight windows on
the second cycle and served all subsequent reads without more fills.

Overwrite three bytes across the boundary between the second and third
ranges. Check the contents, truncate within the changed bytes and check
again before and after read-only reimport. `--cycle batch32` and
`--cycle batch128` repeat the checks with 32 KiB and 128 KiB ranges.

| Build | Filesystem | Total ms | Warmup cycles ms | Median cycles/s | Median p95 µs | Batch ms, runs 1–8 | Cycles/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 1330.199 | 8.324, 5.981, 7.279, 5.706 | 198.0 | 5210.6495 | 161.375, 161.284, 161.796, 164.533, 165.449, 167.159, 161.138, 160.174 | 198, 198, 198, 194, 193, 191, 199, 200 | 5180.015, 5138.771, 5241.284, 5346.182, 5443.140, 5367.194, 5161.839, 5088.374 |
| Before | OpenZFS | 62.131 | 6.084, 0.222, 5.783, 0.205 | 5113.5 | 240.6425 | 6.512, 6.317, 6.482, 5.927, 6.448, 6.015, 6.201, 5.936 | 4914, 5066, 4937, 5399, 4963, 5320, 5161, 5391 | 245.309, 254.226, 235.976, 223.860, 253.485, 275.366, 235.545, 233.778 |
| After | TideFS FUSE | 335.837 | 6.370, 6.573, 6.252, 6.011 | 830.0 | 1260.2235 | 38.183, 37.642, 37.950, 37.614, 38.928, 41.017, 39.299, 39.997 | 838, 850, 843, 851, 822, 780, 814, 800 | 1249.084, 1198.081, 1211.687, 1194.292, 1378.215, 1394.387, 1336.573, 1271.363 |
| After | OpenZFS | 61.911 | 6.025, 0.230, 5.601, 0.236 | 5275.5 | 234.0710 | 6.044, 5.823, 6.089, 5.863, 6.462, 6.162, 7.430, 5.947 | 5295, 5496, 5256, 5458, 4952, 5193, 4307, 5381 | 225.039, 233.177, 234.105, 234.037, 240.133, 225.727, 268.891, 243.318 |

### Reading past 64 pages

The owner served 3,120 of 3,120 warm reads from the cache, up from 208.
Including warmup, the two runs took 435 ms instead of 2,047 ms. The
OpenZFS runs alongside the new build took 43 ms. Both filesystems served
warm data, but the TideFS reads still crossed the FUSE boundary.

Repeat the [full-region comparison](#a-full-region-of-64-pages) with
`warm-reads.py --cycle wide-before` at `tidefs/tidefs@78ba7d025` and
`--cycle wide` on the new build. Read pages 96–160 in order twice, then
run four batches of six laps. Repeat in reverse build order. The old
owner retained 63 pages on pass two but held just three by the end of
the first timed batch. The new owner kept all 65 through a scan of 192
other pages. Both builds returned the changed contents after an overwrite
at page 97 and again after reimport. `--cycle full` checks the same
sequence over pages 96–223, with three laps per timed batch.

| Build | Filesystem | Total ms | Warmup passes ms | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 2046.619 | 40.596, 42.690, 41.280, 42.628 | 1621.0 | 708.0635 | 211.579, 239.851, 237.713, 241.347, 210.280, 241.881, 241.848, 254.925 | 1843, 1626, 1641, 1616, 1855, 1612, 1613, 1530 | 710.410, 670.601, 687.008, 713.695, 693.974, 705.717, 713.766, 820.024 |
| Before | OpenZFS | 42.880 | 3.137, 1.111, 3.355, 0.830 | 93525.5 | 18.5140 | 4.493, 4.166, 4.065, 4.084, 4.174, 4.130, 5.112, 4.223 | 86797, 93616, 95946, 95501, 93435, 94437, 76287, 92359 | 18.829, 19.104, 9.563, 17.886, 19.954, 19.443, 18.199, 9.870 |
| After | TideFS FUSE | 434.780 | 40.656, 42.224, 40.893, 41.512 | 11597.5 | 89.6790 | 35.813, 33.860, 33.446, 33.814, 32.403, 33.880, 32.915, 33.366 | 10890, 11518, 11661, 11534, 12036, 11511, 11849, 11689 | 99.922, 89.097, 89.681, 89.677, 83.583, 96.317, 88.069, 91.415 |
| After | OpenZFS | 43.099 | 3.251, 0.900, 3.152, 0.859 | 90833.5 | 18.7385 | 4.485, 4.169, 4.319, 4.247, 4.268, 4.170, 4.881, 4.397 | 86962, 93546, 90293, 91837, 91374, 93529, 79897, 88691 | 17.819, 16.328, 20.048, 19.748, 18.732, 18.745, 19.435, 16.662 |

### A span starting at byte zero

The loop over pages 0–63 went from 24 to 3,072 hits in 3,072 warm
reads. At `tidefs/tidefs@64a8dbf24`, the owner lost the header when
adding the third page. It retained 63 pages after the second pass but
lost them on the next header fill. Each 384-read batch needed another
192 fills. The new owner keeps all 64 pages and needs no more fills.

Repeat the [full-region comparison](#a-full-region-of-64-pages) with
`warm-reads.py --cycle prefix-before` on the old build and `--cycle prefix`
on the new one. Repeat in reverse order. After the timed batches, scan
pages 64–255 once, reread the loop and overwrite three bytes at page 23.
Both builds returned the changed file before and after reimport.

Including warmup, read time fell from 3,997 to 1,071 ms across both
trials. OpenZFS took 167 ms alongside the new build. Timing varied:
the slowest batch on the new build took 265 ms despite all 384 reads
hitting the cache.

| Build | Filesystem | Total ms | Warmup passes ms | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 3997.248 | 54.658, 59.163, 77.041, 57.062 | 956.0 | 1486.6660 | 389.378, 1067.868, 414.642, 417.414, 311.298, 286.007, 515.888, 346.827 | 986, 360, 926, 920, 1234, 1343, 744, 1107 | 1546.111, 2957.602, 1506.318, 1458.327, 1087.112, 972.603, 2639.462, 1467.014 |
| Before | OpenZFS | 151.473 | 12.852, 7.264, 11.503, 4.995 | 25810.5 | 47.8830 | 17.364, 7.029, 16.656, 11.382, 17.487, 13.442, 18.381, 13.118 | 22115, 54627, 23054, 33737, 21959, 28567, 20891, 29272 | 80.986, 24.496, 50.536, 38.453, 50.982, 45.230, 56.969, 40.238 |
| After | TideFS FUSE | 1071.484 | 52.418, 60.450, 85.554, 71.031 | 5433.5 | 215.8150 | 265.420, 106.752, 61.626, 67.475, 67.215, 64.254, 95.101, 74.189 | 1447, 3597, 6231, 5691, 5713, 5976, 4038, 5176 | 2311.293, 417.250, 191.102, 200.764, 198.081, 216.156, 273.913, 215.474 |
| After | OpenZFS | 167.225 | 9.646, 3.896, 12.290, 3.515 | 22875.0 | 53.7925 | 16.883, 16.371, 18.094, 12.755, 19.929, 16.692, 21.131, 16.023 | 22745, 23456, 21222, 30106, 19268, 23005, 18173, 23965 | 52.824, 54.764, 57.076, 38.219, 58.093, 54.761, 52.790, 48.885 |

### A span across a 256 KiB boundary

Moving the loop from pages 64–127 to 96–159 exposed an alignment limit
at `tidefs/tidefs@b83d61f4f`. The owner missed all 3,072 warm reads on
the shifted loop. With a movable span, all 3,072 hit. The aligned loop
kept all its hits in both builds. A scan of 192 other pages added no
fills and displaced nothing. Each span used the same 256 KiB of payload
and eight-byte bitmap once full.

Use the [64-page setup](#a-full-region-of-64-pages). Run
`warm-reads.py --cycle span-before` with the old release build and
`--cycle span` with the new one. Repeat in reverse order. Then run
`--cycle region` in the same order as an aligned control. The shifted
case scans pages 160–351 and overwrites three bytes in page 119. Both
placements check the changed file before and after reimport.

The totals include both warmup passes in both trials. One second pass
on the shifted loop took 76.5 ms with the new build. The old build also
had a 76 ms pass on the aligned loop. The short trials show the change
in misses more clearly than small differences in hit throughput.

| Pages | Build | Filesystem | Total ms | Warmup passes ms | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---|---:|---|---:|---:|---|---|---|
| 96–159 | Before | TideFS FUSE | 2247.770 | 42.048, 44.036, 53.072, 43.332 | 1505.5 | 725.6350 | 254.461, 255.155, 257.867, 253.290, 254.924, 261.561, 249.211, 278.813 | 1509, 1505, 1489, 1516, 1506, 1468, 1541, 1377 | 702.010, 712.202, 735.783, 715.487, 755.467, 752.298, 675.879, 1052.651 |
| 96–159 | Before | OpenZFS | 54.213 | 4.733, 1.827, 4.484, 1.848 | 77097.5 | 20.1670 | 6.192, 4.209, 5.659, 4.448, 6.022, 4.305, 6.099, 4.386 | 62019, 91225, 67862, 86333, 63764, 89192, 62960, 87543 | 24.151, 17.785, 21.241, 20.196, 20.724, 19.982, 20.138, 15.316 |
| 96–159 | After | TideFS FUSE | 537.057 | 42.299, 76.502, 43.720, 48.185 | 9676.5 | 116.6515 | 37.703, 36.191, 44.985, 51.574, 41.886, 34.378, 43.493, 36.141 | 10185, 10610, 8536, 7446, 9168, 11170, 8829, 10625 | 116.254, 100.198, 157.624, 154.185, 120.043, 95.619, 117.049, 106.587 |
| 96–159 | After | OpenZFS | 62.802 | 3.078, 3.514, 5.031, 2.200 | 73175.0 | 21.3010 | 8.015, 4.592, 8.200, 4.809, 5.774, 4.730, 8.306, 4.552 | 47912, 83625, 46830, 79848, 66502, 81183, 46231, 84350 | 28.166, 19.995, 23.762, 21.248, 20.071, 21.354, 27.623, 16.502 |
| 64–127 | Before | TideFS FUSE | 506.268 | 48.534, 76.026, 48.473, 47.141 | 10854.5 | 102.8695 | 38.336, 38.235, 38.289, 34.825, 35.949, 33.157, 34.122, 33.181 | 10017, 10043, 10029, 11027, 10682, 11581, 11254, 11573 | 109.903, 110.639, 102.731, 107.527, 103.008, 89.721, 92.959, 86.765 |
| 64–127 | Before | OpenZFS | 63.320 | 6.746, 4.987, 4.525, 2.815 | 67672.5 | 20.2205 | 6.729, 7.288, 5.762, 4.472, 5.589, 4.357, 5.803, 4.246 | 57064, 52690, 66639, 85872, 68706, 88142, 66167, 90431 | 31.468, 33.185, 21.103, 16.300, 20.135, 19.596, 20.306, 18.012 |
| 64–127 | After | TideFS FUSE | 466.903 | 44.395, 44.111, 42.689, 45.022 | 10994.0 | 95.4575 | 36.945, 35.504, 45.520, 36.629, 33.620, 33.902, 34.197, 34.370 | 10394, 10816, 8436, 10484, 11422, 11327, 11229, 11172 | 123.983, 94.713, 123.957, 101.256, 96.202, 91.231, 91.855, 89.198 |
| 64–127 | After | OpenZFS | 65.836 | 4.401, 1.744, 4.307, 1.598 | 65739.5 | 20.6680 | 5.481, 6.328, 11.819, 9.662, 6.252, 4.275, 5.357, 4.612 | 70057, 60687, 32489, 39745, 61422, 89818, 71687, 83258 | 20.559, 24.858, 33.638, 30.287, 20.434, 16.049, 20.777, 20.466 |

### A full region of 64 pages

The owner served 3,072 warm reads from one entry. At
`tidefs/tidefs@08c1c8f26`, it missed all 3,072. Median throughput rose
from 1,581.5 to 11,979.5 reads/s. The first two passes took slightly
longer with the new build. Including those passes, the two trials took
436 ms in read batches instead of 2,146 ms. OpenZFS took 41 ms alongside
the new build.

Use the [eight-page setup](#eight-pages-from-a-cold-start) with
`warm-reads.py --cycle region-before` for the previous release build
and `--cycle region` for the new build. Repeat in reverse order. Each
pass visits pages 64 through 127 in steps of 23, wrapping within the
region. Both builds miss on the first two passes. The first pass fills
nothing. On the second pass the new owner retains 256 KiB of payload
plus an eight-byte bitmap. After the four warm batches per trial, the
reader scans pages 128 through 319 once. It checks for no new fills or
displacements, then rereads the original region. The script checks
invalidation after overwriting part of page 87 and verifies the file
after reimport.

Total time sums the two 64-read passes and four 384-read batches in each
trial. It excludes status checks and the post-test scan. Throughput and
p95 below cover the eight warm batches.

| Build | Filesystem | Total ms | First and second pass ms, trials 1 and 2 | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 2145.819 | 40.601, 40.244, 41.294, 41.515 | 1581.5 | 684.2385 | 243.497, 244.380, 278.054, 249.735, 242.163, 241.649, 241.548, 241.139 | 1577, 1571, 1381, 1538, 1586, 1589, 1590, 1592 | 709.071, 704.072, 1334.532, 730.339, 664.405, 662.964, 662.064, 659.017 |
| Before | OpenZFS | 42.998 | 3.662, 0.678, 3.392, 1.311 | 93238.5 | 18.3525 | 4.290, 4.101, 4.742, 4.049, 4.435, 4.103, 4.133, 4.104 | 89521, 93646, 80984, 94839, 86581, 93596, 92920, 93557 | 19.269, 18.073, 18.632, 18.911, 19.800, 15.455, 12.712, 14.570 |
| After | TideFS FUSE | 435.831 | 41.732, 42.554, 42.483, 42.876 | 11979.5 | 87.5500 | 31.719, 32.397, 30.904, 31.694, 32.981, 32.979, 42.290, 31.222 | 12106, 11853, 12426, 12116, 11643, 11644, 9080, 12299 | 85.208, 89.562, 85.184, 85.538, 90.175, 90.578, 232.985, 83.131 |
| After | OpenZFS | 41.403 | 3.189, 0.870, 3.364, 0.772 | 94414.5 | 19.3010 | 4.103, 3.954, 4.032, 3.966, 4.532, 4.124, 4.483, 4.015 | 93595, 97122, 95234, 96832, 84740, 93114, 85665, 95646 | 19.571, 17.538, 19.035, 18.922, 19.841, 19.567, 19.705, 16.125 |

### One completion time for a cache hit

For hits without access-time work, the owner now uses the time it
finished copying the reply for both the Pool probe and the handler
histogram. The histogram excludes the final counter update and lock
release on those hits. The owner still records one handler sample on
misses, errors and hits that need access-time work.

Run the [probe comparison](#time-inside-a-read-cache-probe) with
`warm-reads.py --cycle probe` on both builds. Compare `tidefs/tidefs@8df851a8e`
with the new release build, then repeat in reverse order. Both served all
3,072 timed reads from the owner cache. Median throughput rose from
11,932 to 12,282.5 reads/s. The batches overlap, so the timing alone
doesn't establish a speedup.

In a separate trace on the same guest, warm pages 23 and 37 with eight
alternating reads. Attach `strace -f -c` to the mounted owner, issue
1,024 more reads and detach before checking the four initial misses and
1,028 hits. The two builds each made 1,024 `read` and 1,024 `writev`
calls. The `clock_gettime` count fell from 3,077 to 2,053. The count
includes background threads. On hosts that read the clock without a
system call, this trace cannot count those reads.

| Build | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 11932.0 | 85.8555 | 32.252, 32.009, 32.933, 33.210, 32.112, 30.614, 30.814, 38.627 | 11906, 11997, 11660, 11563, 11958, 12543, 12462, 9941 | 85.365, 84.837, 88.295, 88.142, 86.346, 79.984, 82.554, 102.349 |
| Before | OpenZFS | 98385.0 | 15.6935 | 4.212, 3.810, 3.927, 3.913, 3.937, 3.893, 3.889, 3.802 | 91164, 100790, 97777, 98125, 97535, 98645, 98747, 100991 | 15.403, 15.446, 18.624, 15.941, 16.033, 16.672, 12.850, 10.210 |
| After | TideFS FUSE | 12282.5 | 84.8395 | 32.493, 32.349, 31.195, 31.334, 30.376, 29.768, 30.021, 32.083 | 11818, 11870, 12310, 12255, 12641, 12900, 12791, 11969 | 86.469, 86.529, 84.224, 85.455, 81.206, 78.249, 79.884, 85.683 |
| After | OpenZFS | 95483.0 | 17.6200 | 4.127, 4.113, 4.176, 3.994, 4.050, 3.938, 3.981, 3.980 | 93043, 93356, 91945, 96156, 94810, 97506, 96468, 96491 | 19.086, 18.136, 19.295, 14.424, 16.966, 16.651, 17.648, 17.592 |

### Time inside a read cache probe

For 3,072 serial hits the owner recorded 5,514,744 ns from read dispatch
through copying the cached bytes. The reader spent 230,957,237 ns in
`pread` calls. That gives means of 1.80 and 75.18 µs per read. The probe
accounted for 2.4% of the total. These measurements don't distinguish
scheduling, transport and other work outside the probe.

Run the [eight-page comparison](#eight-pages-from-a-cold-start) with
`warm-reads.py --cycle loop` at `tidefs/tidefs@a1238d24d` and `--cycle probe`
with the new release build. Repeat in reverse order. Sum the eight TideFS
`activity.hit_probe_ns` deltas and compare with the sum of `pread_ns`.
The script checks that only miss time advances during warmup and the
one-pass scan. Only hit time advances during the timed batches. The
`--separate-pools` check also compares text and JSON, runs another owner
and reimports that Pool without changing the first owner's totals.

Median throughput fell 1.3% on the eight-page loop and rose 0.3% on the
separate paired three-page control. Both changes were smaller than the
spread across runs. Each probe adds a clock read and a saturating add
under the existing cache lock.

| Build, case | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before, eight | TideFS FUSE | 12041.5 | 85.3345 | 29.604, 29.036, 29.108, 70.400, 31.803, 32.140, 31.975, 32.682 | 12971, 13225, 13192, 5455, 12074, 11948, 12009, 11750 | 79.270, 77.223, 75.639, 347.829, 85.382, 87.664, 85.287, 88.926 |
| Before, eight | OpenZFS | 94393.5 | 13.6515 | 4.079, 4.057, 4.027, 3.967, 4.326, 4.094, 4.172, 3.939 | 94134, 94653, 95368, 96808, 88774, 93798, 92038, 97480 | 13.486, 13.817, 9.072, 9.249, 19.233, 14.626, 18.708, 10.846 |
| After, eight | TideFS FUSE | 11886.0 | 85.0595 | 31.969, 31.389, 32.653, 33.683, 32.991, 33.036, 30.864, 30.222 | 12012, 12233, 11760, 11400, 11640, 11624, 12442, 12706 | 85.542, 84.533, 84.577, 99.560, 90.265, 90.487, 83.932, 79.321 |
| After, eight | OpenZFS | 95285.0 | 17.8000 | 3.883, 3.904, 4.856, 4.719, 4.042, 4.069, 4.018, 3.923 | 98903, 98351, 79070, 81372, 95004, 94370, 95566, 97878 | 8.655, 9.223, 18.854, 17.616, 19.063, 17.984, 18.230, 13.506 |
| Before, three | TideFS paired | 12173.0 | 86.5970 | 335.946, 343.062, 315.859, 374.182, 336.847, 327.258, 404.853, 329.849 | 12189, 11937, 12965, 10944, 12157, 12513, 10115, 12415 | 87.145, 92.300, 81.765, 104.657, 86.049, 82.152, 103.182, 82.943 |
| After, three | TideFS paired | 12206.0 | 86.1400 | 325.320, 321.671, 339.321, 362.324, 335.298, 337.045, 331.281, 335.681 | 12588, 12730, 12068, 11302, 12213, 12150, 12361, 12199 | 80.281, 80.044, 87.503, 96.349, 86.114, 86.166, 82.505, 86.408 |

### Eight pages from a cold start

After two passes through eight pages, the owner served all 3,072 timed
reads from one entry. At `tidefs/tidefs@8e663887b` it missed all 3,072.
Median throughput rose from 1,525 to 11,936.5 reads/s and median batch
p95 fell from 722 to 91 µs. OpenZFS reached 88,803 reads/s alongside
the new build.

Use the [three-window setup](#three-interior-windows) with
`warm-reads.py --cycle cold` for the previous release build and
`--cycle loop` for the new build. Repeat in reverse order with fresh
Pools. The reader visits pages 23, 37, 61, 12, 31, 57, 14 and 33. The
first eight requests fill nothing. The next eight still miss, but the
new owner keeps 32 KiB of payload and an eight-byte bitmap. Its four
fixed demand hints cost 32 additional bytes per adapter in total.

After four timed batches of 384 reads per filesystem, the script reads
pages 64 through 255 once on TideFS. It checks for 192 misses, no new
fills or displacements, then reads the original eight pages again. All
eight still hit on the new build. The script checks invalidation and
reimport after overwriting part of page 37.

| Build | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 1525.0 | 722.3185 | 252.953, 252.290, 255.204, 276.137, 251.124, 248.578, 241.801, 251.311 | 1518, 1522, 1505, 1391, 1529, 1545, 1588, 1528 | 727.613, 717.024, 737.611, 1004.683, 696.369, 705.694, 687.130, 735.133 |
| Before | OpenZFS | 90252.0 | 19.1765 | 5.186, 4.298, 4.406, 4.011, 4.242, 4.021, 4.267, 4.200 | 74045, 89337, 87150, 95744, 90517, 95497, 89987, 91428 | 20.800, 20.147, 19.756, 11.486, 19.711, 8.097, 15.493, 18.642 |
| After | TideFS FUSE | 11936.5 | 90.8550 | 31.520, 31.410, 32.526, 37.391, 33.249, 31.821, 30.795, 40.010 | 12183, 12225, 11806, 10270, 11549, 12067, 12469, 9598 | 86.216, 89.890, 91.820, 112.992, 96.472, 88.891, 83.663, 163.409 |
| After | OpenZFS | 88803.0 | 19.5445 | 4.430, 4.332, 4.469, 4.337, 4.304, 4.224, 4.183, 4.316 | 86691, 88635, 85925, 88541, 89229, 90902, 91796, 88971 | 20.238, 19.753, 20.147, 19.733, 15.736, 14.042, 18.253, 19.356 |

### Retaining returning pages

The owner missed 30 times instead of 586 in 2,880 reads of 4 KiB each.
Median throughput rose from 3,774.5 to 8,915 reads/s and median batch
p95 fell from 817 to 132 µs. OpenZFS reached 78,988.5 reads/s in the
comparison with the new build. Batch times varied on both filesystems.
With three fixed offsets the two TideFS builds differed by less than 3%
in median throughput.

Use the [moving-window workload](#moving-one-of-three-windows) below.
Run `warm-reads.py --shift counters` with `tidefs/tidefs@0c6242d27` and
`--shift cluster` with the new build. Repeat in reverse order with fresh
Pools. Use the same paired three-page control as in that workload.

Each fresh owner starts with three windows. Five new pages miss twice
and displace five pages. Each displaced page returns once before joining
the entry. That gives 15 misses in the first 360-read batch and none in
the next three. The new build copies 16, 20, 24, 28 and 32 KiB into
successive buffers as the entry grows. Each buffer also holds an
eight-byte bitmap. The final buffer uses 20,488 more bytes than the
three-window control. The script checks the live charge in text and JSON,
overwrites one byte in page 31, checks that the owner released the full
entry and compares the entire file after reimport.

| Build, case | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before, moving | TideFS FUSE | 3774.5 | 817.1490 | 96.339, 114.277, 122.746, 107.581, 85.297, 94.430, 78.246, 82.896 | 3737, 3150, 2933, 3346, 4221, 3812, 4601, 4343 | 815.386, 972.711, 906.146, 1010.224, 818.912, 703.617, 640.997, 650.062 |
| Before, moving | OpenZFS | 68086.0 | 16.0555 | 15.537, 15.076, 7.047, 3.856, 5.262, 4.138, 5.313, 3.938 | 23170, 23879, 51086, 93361, 68419, 86999, 67753, 91419 | 49.604, 47.304, 18.025, 9.525, 16.078, 13.819, 16.033, 12.438 |
| After, moving | TideFS FUSE | 8915.0 | 131.8955 | 75.828, 50.943, 39.070, 41.780, 52.677, 36.100, 36.001, 36.483 | 4748, 7067, 9214, 8616, 6834, 9972, 10000, 9868 | 299.948, 167.822, 131.497, 132.294, 179.228, 112.113, 114.496, 116.960 |
| After, moving | OpenZFS | 78988.5 | 16.0450 | 5.644, 4.155, 8.112, 4.377, 4.754, 4.217, 5.229, 4.201 | 63784, 86634, 44377, 82257, 75720, 85359, 68851, 85696 | 16.074, 14.506, 24.133, 16.016, 13.038, 17.464, 17.943, 11.757 |
| Before, fixed | TideFS paired | 11068.5 | 100.8055 | 410.539, 361.548, 344.944, 368.054, 491.541, 398.226, 359.138, 371.916 | 9975, 11326, 11871, 11126, 8331, 10283, 11402, 11011 | 121.535, 99.697, 90.450, 100.338, 205.230, 110.886, 98.336, 101.273 |
| After, fixed | TideFS paired | 11338.0 | 100.4590 | 359.182, 353.932, 408.708, 412.562, 335.935, 347.567, 363.191, 386.381 | 11401, 11570, 10019, 9926, 12190, 11782, 11275, 10598 | 103.144, 97.774, 124.961, 107.853, 90.058, 89.859, 97.463, 109.005 |

### Returning to a displaced window

Remembering eight displaced offsets per file hint cut misses from 1,152
to 586 in 2,880 reads. Median throughput rose from 3,282 to 5,130 reads/s.
Median batch p95 fell from 627 to 600 µs. OpenZFS reached 87,379 reads/s
in the comparison with the new build. The owner kept the same 12 KiB
of payload. Four fixed hints grew from 32 to 64 bytes each.

Use the [moving-window workload](#moving-one-of-three-windows) below.
Run `warm-reads.py --shift retain` with `tidefs/tidefs@bf277a763` and
`--shift history` with the new build. Repeat in reverse order with fresh
Pools. Five new pages miss twice. Page 61 has already left the cache,
so the owner can keep it on its first return. The first 360-read batch
misses 77 times and later batches miss 72 times. Each batch fills 72
windows. The script checks bytes, hits, misses, fills and Pool charges.

Use `--shift counters` to check the same workload in text and JSON
status. Across four batches expect 288 `window_displacements` and 283
`window_history_misses`. Five of the moving pages start without history.
The script reimports the Pool, checks that both counters start at zero
and compares the file with its original bytes.

In a separate trace, follow the mounted owner with `strace -f -yy`
after the six warmup reads. Count the bytes returned by member file
reads during the first 60 requests. The old build made 24 reads of
131,244 bytes. The new one made 17. Including metadata, the member
returned 3,221,472 and 2,281,876 bytes respectively. Both builds filled
12 windows. These are bytes returned by system calls, not physical I/O.

| Build | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before | TideFS FUSE | 3282.0 | 627.4280 | 106.535, 105.758, 107.049, 107.933, 116.108, 111.481, 126.779, 120.650 | 3379, 3404, 3363, 3335, 3101, 3229, 2840, 2984 | 619.140, 618.177, 625.602, 622.562, 629.254, 642.411, 950.343, 934.282 |
| Before | OpenZFS | 80429.0 | 18.6790 | 4.466, 4.019, 7.012, 4.013, 9.812, 8.122, 4.486, 3.815 | 80600, 89581, 51337, 89702, 36691, 44327, 80258, 94364 | 13.635, 16.719, 23.135, 18.106, 30.202, 28.410, 19.252, 15.558 |
| After | TideFS FUSE | 5130.0 | 599.6205 | 79.367, 78.187, 69.312, 70.250, 71.843, 67.933, 70.108, 68.731 | 4536, 4604, 5194, 5125, 5011, 5299, 5135, 5238 | 620.105, 626.842, 593.505, 592.581, 628.380, 594.827, 604.414, 581.514 |
| After | OpenZFS | 87379.0 | 14.6265 | 4.503, 4.045, 4.702, 3.957, 4.198, 3.992, 4.471, 3.968 | 79954, 88994, 76555, 90980, 85764, 90170, 80517, 90717 | 15.182, 14.071, 16.079, 19.292, 11.941, 10.547, 19.359, 12.906 |

### Moving one of three windows

Across 2,880 reads of 4 KiB each, the owner served 1,728 hits instead
of 1,148. Median throughput rose from 2,395.5 to 3,208 reads/s. Median
p95 latency rose from 659 to 701 µs. OpenZFS reached 86,485 reads/s in
the comparison with the new build. With all three offsets fixed, the
TideFS builds differed by less than 1% in median throughput.

Run `warm-reads.py` in the same private guest setup as the three-window
comparison. Use `--shift control` for `tidefs/tidefs@b2cca9f09` and
`--shift retain` for the new build, then repeat in reverse order. Warm
pages 23, 37 and 61 twice. Read pages 23 and 37 once each, then read
a third page three times. Move that page through 12, 31, 57, 14, 33 and
61. Repeat the sequence 12 times per batch. Alternate filesystem order
across four batches. Verify every read as UID/GID 65534 after advising
`DONTNEED` for the requested page. Check status outside the timers.

The new build hit both fixed pages. The moving page missed twice, then
hit. Each batch produced 216 hits and 72 fills at the same charge. The
owner reused the 12 KiB buffer and shifted up to 8 KiB inside it to
keep the windows in file order. The paired fixed-offset control ran
separate TideFS Pools in alternating order. Warm pages 23, 37 and 61
nine reads in total, then run 63 untimed reads and 4,095 timed reads
per batch. Check that the owner served all timed reads from the cache.

| Build, case | Filesystem | Median reads/s | Median p95 µs | Batch ms, runs 1–8 | Reads/s, runs 1–8 | p95 µs, runs 1–8 |
|---|---|---:|---:|---|---|---|
| Before, moving | TideFS FUSE | 2395.5 | 659.3185 | 149.952, 141.793, 144.366, 141.864, 150.601, 151.258, 158.752, 156.402 | 2401, 2539, 2494, 2538, 2390, 2380, 2268, 2302 | 665.351, 614.955, 636.090, 621.572, 659.449, 659.188, 734.758, 708.462 |
| Before, moving | OpenZFS | 87152.5 | 19.8840 | 3.751, 3.907, 3.998, 4.088, 5.488, 4.345, 5.402, 4.174 | 95963, 92137, 90045, 88065, 65599, 82857, 66642, 86240 | 13.103, 17.618, 19.233, 19.711, 21.896, 20.057, 20.698, 20.396 |
| After, moving | TideFS FUSE | 3208.0 | 701.4840 | 119.639, 115.153, 101.959, 101.620, 108.136, 109.430, 117.986, 129.911 | 3009, 3126, 3531, 3543, 3329, 3290, 3051, 2771 | 881.804, 757.390, 580.734, 578.387, 643.101, 645.578, 929.687, 959.590 |
| After, moving | OpenZFS | 86485.0 | 16.5070 | 4.252, 4.077, 3.880, 3.839, 4.338, 4.522, 4.901, 3.855 | 84661, 88309, 92781, 93770, 82993, 79615, 73451, 93379 | 13.368, 17.672, 14.758, 19.727, 17.425, 15.589, 20.206, 14.967 |
| Before, fixed | TideFS paired | 12260.0 | 83.7425 | 335.184, 327.666, 325.982, 402.137, 329.642, 348.381, 332.837, 339.530 | 12217, 12497, 12562, 10183, 12423, 11754, 12303, 12061 | 83.929, 83.138, 81.660, 103.168, 83.556, 79.980, 84.901, 85.474 |
| After, fixed | TideFS paired | 12240.0 | 86.4955 | 344.657, 328.280, 334.935, 334.179, 333.267, 338.958, 332.810, 352.398 | 11881, 12474, 12226, 12254, 12287, 12081, 12304, 11620 | 87.197, 81.990, 87.831, 88.224, 82.479, 85.794, 85.423, 93.321 |


<a id="mounted-reads-on-offline-dad3def9"></a>

The CLI from [offline `tidefs/tidefs@dad3def9`](../offline-transfer/README.md#offline-verified-dad3def9)
passed both fixtures on Linux `6.8.0-147-generic` with OpenZFS `2.2.2`.
The three-window case served all 1,536 timed reads from the owner cache;
the next synced write invalidated the windows. The read-only case served
2,048 reopens without another owner data read. A writable mount still
checked the overwritten and truncated file, and both cases verified
exact bytes after reimport. This is signature-verified installed CLI
coverage on a stock FUSE host, not a packaged-kernel or sustained test.

| Focused comparison | Median calls/s, TideFS / OpenZFS | Median p95, TideFS / OpenZFS (µs) |
| --- | ---: | ---: |
| Three warm windows with Linux pages dropped | 5,316 / 44,063 | 397.8 / 22.5 |
| Read-only buffered reopens | 1,106 / 16,744 | 2,408.6 / 87.4 |

The Rocq check closed all 49 reported `CachedWholeFileRead.v` properties;
it does not prove the FUSE transport or retention under kernel pressure.
Trial log SHA-256: `179565f43334788368c2adb29e0eccbf866a79b1348a4b56c2037d10b8ca70a3`.

## Compare retention under a synced writer

Run `compare.py` in the same private mount namespace and tmpfs as `run.py`:

```sh
unshare --mount --propagation private sh -ec '
  mount -t tmpfs -o mode=0755,size=4m tmpfs /run
  mkdir /run/tidefs
  exec python3 validation/mounted-ram-admission/compare.py "$1" "$2"
' sh "$tidefsctl" "$scratch"
```

Each arm creates fresh file-backed singleton Pools. The reader runs with
zero or one host slot; the separate writer has no slot in either arm. A
slot admits both whole-file payload retention and the inode cache. On one
open descriptor, the runner reads the same 64 KiB file once to fill, then
48 times at 25 ms offered intervals. Before each read it drops this file's
clean Linux pages and checks that none are resident using `mincore`. It does
not drop backing-file caches. The writer offers 24 fixed 4 KiB overwrites
at 50 ms intervals and calls `fsync` after each. It drains all writes and
checks the final exact file after owner kill and reopen. This is not a
power-cut test. Four pairs alternate arm order by default.

The JSON lines report operation start and completion times. To include
queueing, subtract each operation's scheduled time from its completion,
not its actual start. The offered time is `start` plus the zero-based
operation index times its interval. Add the separate fill wait once to
the reader total. `--pairs 1 --trace` performs a diagnostic run with
`strace` to count FUSE READ requests and member preads during the repeat
wave. The member count includes daemon activity outside the read requests.
Do not compare traced timings with untraced runs.

On Linux `7.0.0-44-generic`, a release build from
`tidefs/tidefs@4f3734e86` completed four pairs. All 48 repeat reads in each
arm overlapped at least one synced write. The separate traced pair counted
356 member preads with bypass and 28 with retention. These are syscalls,
not device operations. Read service p95 improved in all four untraced pairs;
the median of the four run p95 values was 20.08 ms with bypass and 5.18 ms
with retention. Writer offered-to-completion p95 improved in two pairs and
worsened in two. Including fill and both queues, total offered-request wait
also improved in only two pairs. Guest CPU steal was 30–34%. The trace
establishes less member-read work, but these timings do not justify wider
admission, a policy change, or a competitive performance claim.

Evidence SHA-256:

- Release CLI: `3ca4d6fe8a4e77c94520bdb00e16991c0b8f804e144499eb66693f3bf67d2784`
- Four untraced pairs: `f512eba6061f7df312529e1dbb80f31ccbcb8633b2ad23ee809f8e0e1d06373b`
- Separate traced pair: `2ac48df3657c0bdf6aa325d99ea083b7935e6c0e3e142b215d492c60e1c1347c`

### Repeat at lower offered load

Set `--writer-interval-ms` to `300`, `600`, or `1200` to keep the request
counts fixed and space the reads at half the selected write interval. The
runner counts a write as late if it completes more than one interval after
its scheduled time. It also reports offered-to-completion p95 for each
queue and combined wait across both queues, including the initial fill
once. Treat a pair with a late write in either arm as a backlogged control,
not as evidence about a writer that keeps up.

The follow-up used the same release CLI and Linux guest as the 50 ms run.
Each completed arm checked the exact final synced file after owner kill
and reopen. The counts below show how many complete pairs improved with
retention; they do not establish which cache component caused a change.

| Write interval | Complete pairs | Pairs with no late writes in either arm | Lower read service p95 | Lower writer offered p95 | Lower combined wait |
| --- | ---: | ---: | ---: | ---: | ---: |
| 300 ms | 3 | 0 | 2 | 3 | 3 |
| 600 ms | 4 | 1 | 1 | 1 | 1 |
| 1,200 ms | 3 | 3 | 0 | 1 | 1 |

The fourth 300 ms pair stopped when the final arm's pre-wave status probe
returned retryable `owner_busy`; the table excludes that pair. At
1,200 ms, the median run read service p95 was 4.70 ms with bypass and
36.73 ms with retention. CPU steal still ranged from 20–24%, and the two
policies change inode and payload retention together. The slower read tail
is an observation for this run, not a causal estimate or an OpenZFS/Ceph
comparison. The result does not justify changing admission. A quieter
host and separate inode and payload controls would be needed to isolate
the source of the tail difference.

Paced-run log SHA-256:

- 300 ms, incomplete: `c0aa83dd88c5e003be5ca062a226fe2fc7c6efb87249d58ccd42b05a3f66fe40`
- 600 ms: `26c1650f05729cc3c2fadc39d7c3c4dfcb2b28be1e250714ad87eb18351a742b`
- 1,200 ms: `bc0216f6bf828747588aae92551ad09b691d2a491d893ee8693e9c89ec02ba36`

### Rotate whole files at the Pool limit

The owner warmed eight consecutive files in two passes instead of nine.
Both policies took eight cold 96 KiB entries from siblings. Pool status
reported 754,400 bytes of credit in each run, including table growth.

Use the three-dataset setup from `--pool-payload`. Keep eight 92 KiB
files open on the third dataset, all in one aligned block of 32 inode
numbers. Before each read, drop clean Linux pages and check the returned
bytes against that file's pattern. Run `run.py --file-pressure` with the
mode for each build:

| Mode | Owner | Deferrals in passes 1–9 | Hits in passes 2–9 | Next 128 reads |
| --- | --- | ---: | ---: | ---: |
| `control` | `tidefs/tidefs@08bc3137b`, four files | 72 | 0 | 0 hits |
| `reset` | `tidefs/tidefs@06e1ed4a7`, clear all groups on each fill | 36 | 28 | 128 hits |
| `rotate` | Keep other refused files in the funded group | 8 | 56 | 128 hits |

No first pass moved any credit. The four-file owner forgot each refusal
before the file could repeat. Clearing all groups on success allowed one
grant per pass. Keeping the rest of the group allowed eight grants on
pass two, one for each repeated read.

Passes 2–9 took 242 ms with `reset` and 130 ms with `rotate` in one
pair of debug builds. Build work overlapped the runs. Use the hit counts
to assess admission. Both owners served eight more hits after a sibling
unmounted. All eight files matched after a read-only reimport. The
window check at `tidefs/tidefs@3ee7a5235` reported three deferrals, two
grants and 35 hits. Use `--window-pressure alternate-before` to repeat it.

### Rotate mixed file sizes at the Pool limit

With eight different lengths, the mounted owner served 128 of 128 warm
reads from cache, up from zero. Run `--file-pressure mixed-control` with
`tidefs/tidefs@c2c48a34b` and `--file-pressure mixed` with the size table.
Use the same three datasets as `--file-pressure rotate`, but fill both
children first. Read eight consecutive files from the `noatime` root,
starting at 92 KiB and adding 512 bytes per file. All eight inode numbers
must fall in the same aligned block of 15.

Neither first pass moved any credit. On the second pass, the new owner
received 768,736 bytes including tables, in eight grants. The old owner
continued to defer all eight files. The 128 warm reads took 315 ms before
and 124 ms after in one pair of debug runs. The new owner served eight
more hits after a sibling unmounted. All eight files matched after a
read-only reimport.

### Read the last partial page on a child mount

Run `--file-pressure child-before` with `tidefs/tidefs@3da10a08f` and
`--file-pressure child` with daemon retention enabled on the child.
Both mounts use `noatime`. Put the same eight mixed lengths on the child
and fill the root and the other child first. Drop clean Linux pages
before each read and check the returned bytes.

Both runs took eight grants and 768,736 bytes of credit. Before the
change, only the file ending on a page boundary hit. The daemon served
16 of 128 warm reads in that run and 128 of 128 after the change. The
warm passes took 444 ms and 31 ms in one pair of debug runs. Build work
overlapped the runs, so compare hit counts rather than elapsed time.

After a sibling unmounted, the child served another eight hits. Closing
and reopening the last file added one more. A write 8 KiB beyond the
96 KiB request extended the file. The open reader saw the zero-filled
gap up to the request boundary and the new tail at the write offset.
The entire file matched after a read-only reimport.

### Rotate windows at the Pool limit

Run `--window-pressure rotate-before` with `tidefs/tidefs@ea5758837`
and `--window-pressure rotate` with grouped windows. Fill both child
datasets with cold 96 KiB entries. On the root, read the middle 92 KiB
of eight files in order. Discard Linux pages before each read and check
the bytes against that file's pattern.

The first pass records partial reads. The second tries to retain them.
Neither pass should displace a donor. Compare `refused_windows` and
`refusal_groups` in text and JSON for the Pool and the root dataset.
Count hits over the next eight passes and then over 16 warm passes.

| Owner | Windows / groups after pass 2 | Refusals through pass 26 | Hits on passes 3–10 | Hits on passes 11–26 |
|---|---:|---:|---:|---:|
| `rotate-before` | 4 / 4 | 200 | 0 / 64 | 0 / 128 |
| `rotate` | 8 / 1 | 8 | 56 / 64 | 128 / 128 |

The first owner kept forgetting each window before its next read.
With grouped windows, eight grants on pass 3 transferred 754,400 bytes
for 753,664 bytes of payload and 736 bytes of tables. The children gave
up eight cold 96 KiB entries in total. After one child unmounted, all
eight windows hit again. All eight files matched after read-only
reimport. The 128 warm reads took 324 ms and 48 ms in one pair of
debug runs with concurrent builds. Use the hit counts to assess the
admission change, not the timings to predict throughput.

### Detect refusal history losses

Run `--window-pressure offsets-control` with `tidefs/tidefs@03254180f`
and `--window-pressure offsets` with per-file starting pages. Start
each read 4 KiB farther into its file than the previous one. The eight
readers request 92 KiB apiece, starting at pages 23 through 30. Run
`--window-pressure rotate` at the same Pool limit to compare reads
that start at the same page. Check `refusal_history_losses` in the
Pool's `activity` and the root's `mount_activity` in both text and JSON.

In `offsets-control`, the root and Pool both reported four losses
after eight refusals and 196 after 200. Neither child reported any.
The owner still remembered four windows. Repeating the newest one
alone transferred 94,396 bytes and moved the root from
`uncharged_history` to `datasets`. Three windows remained pending.
The loss count stayed at 196 through the grant and a child unmount,
then dropped to zero on reimport.

| `--window-pressure` | Groups after pass 2 | Refusal losses through pass 26 | Hits on passes 11–26 |
|---|---:|---:|---:|
| `offsets-control` | 4 | 196 | 0 / 128 |
| `offsets` | 2 | 0 | 128 / 128 |
| `rotate` | 1 | 0 | 128 / 128 |

With per-file starting pages, `offsets` and `rotate` both transferred
754,400 bytes in eight grants. Neither displaced a donor on the first
two passes. After a child unmounted, all eight windows hit again. The
files matched after read-only reimport. The 128 warm reads at different
offsets took 398 ms before and 92 ms after in one pair of debug runs
with concurrent builds. Use the hit counts to assess admission.

### See refused reads before a dataset receives space

Run `--file-pressure history` on the child and `--window-pressure history`
on the root. Both checks use three mounted datasets. Compare the Pool's
`read history` line with `mounted_read_cache.history` in JSON. Before
the first grant, look up the requester in `uncharged_history`. When it
receives space, find it under `datasets` instead. Check `mount_history`
in both cases and compare it with the same dataset in text status.

The child reported eight files in one refusal group. The root showed
history but no refusals after its first two partial reads. The next two
reads left two refused windows. A single group can hold both when the
inode numbers fall in the same block of 32. Check `refused_windows`
after each retry, before reading either file again:

| `--window-pressure` | After first retry | After second retry | Grants on that pass |
|---|---:|---:|---:|
| `alternate-before` on `tidefs/tidefs@3f51e9a40` | 0 | 1 | 1 |
| `history` | 1 | 0 | 2 |

The first grant used to erase both refusals. The second file had to
miss again to qualify. Keeping its refusal saves one 80 KiB miss.
In both runs, check for two 96 KiB donor evictions, two hits after a
sibling unmounts and a drop in group capacity from 12 to 8. After
reimport, check that both lists are empty before the first read.

### Spend all four probes on sibling mounts

Run `four-sibling-probes.py TIDEFSCTL SCRATCH` in a fresh private runtime.
The root and four children share one full Pool. Only the fourth sibling
has a cold copy large enough to fund the root refill. The first refusal
leaves every charge unchanged. The next read reaches that donor and the
following read hits the owner cache. Use `--control` with
`tidefs/tidefs@8baf981df6` to check that counting the requesting mount
costs one extra read. The fixture checks the bytes, EOF, and unchanged
charges on the other siblings.

### Choose a fundable cold sibling victim

Run `fundable-cold.py TIDEFSCTL SCRATCH` in a fresh private runtime.
The fixture fills the Pool through four mounted datasets. A 96 KiB
cold copy could fund the requested growth but would leave its donor
smaller than the recipient. The next 76 KiB copy fits both constraints.
The first read records demand without evicting either copy. The next
read should transfer 69,640 bytes, evict only the smaller copy, and
leave both unrelated datasets unchanged. The next read hits the owner
cache with exact bytes. Use `--control` with `tidefs/tidefs@f7fe9509c0`
to reproduce one failed retry before the same transfer.

Run the same fixture with `--budget-bytes current` to check live denied
growth. The first read asks for 69,640 bytes (68 KiB of payload and eight
table bytes) and defers. The second asks for the same amount, then gets
a grant from the sibling. The requester and Pool both report 139,280
denied bytes, not the 77,824 bytes the donor evicted. The following hit
does not add to the total. Detaching the requester moves its activity
to the Pool's retired total; read-only reimport resets the counter.
The fixture checks text, full JSON, and both narrow JSON status modes.
Use `--budget-bytes legacy` on a build without the field to compare
admission, eviction, and retained bytes.

### Fund a second 4 KiB window at the Pool limit

Run `pair-window-credit.py TIDEFSCTL SCRATCH` in a fresh private runtime.
The fixture fills four datasets of one Pool and pays for one 4 KiB page
of the target file. The next page first records demand, then refuses
admission without displacing the paid page. On the exact retry, the
recipient can grow the existing entry by 4 KiB, funded by one cold
8 KiB donor copy. Check both datasets through `pool status`, then compare
the bytes from both windows and verify EOF.

Use `--control` with `tidefs/tidefs@31b461cccf` to check that the old
owner refuses the same second window again. This fixture measures cache
admission and reuse, not general read throughput.

### Prepare a payload before sibling donation

The ordinary file and window refill paths now prepare the recipient's
payload before asking a donor to evict. The cache unit test injects an
allocation failure on a repeated refusal. It checks that no donor is
probed, both charges stay unchanged, and the next retry can still
install the exact bytes.

On Linux `7.0.0-44-generic`, run `fundable-cold.py` and
`pair-window-credit.py` against the previous and candidate binaries.
The comparison with `tidefs/tidefs@57c4089cdd` produced the same
69,640-byte file grant and 77,824-byte eviction on the second read.
The two-page control granted 4,096 bytes from an 8,192-byte donor and
verified three exact hits. These are mounted success cases; the unit
test covers allocation failure. Neither test measures throughput.

### Track refill pressure by dataset

Run `run.py` with each option below on the Linux FUSE owner. Compare
`mounted_read_cache.activity` with the receiving dataset's `mount_activity`
and both text rows. The other datasets reported zero requester events.
The donor reported one `sibling_evictions` event per grant. Recheck after
unmounting a sibling, then export and reimport to check the reset.

| Option | Deferrals | Failed retries | Grants | Bytes granted |
|---|---:|---:|---:|---:|
| `--pool-payload` | 1 | 0 | 1 | 65,724 |
| `--refused-refill` | 1 | 0 | 1 | 61,440 |
| `--window-pressure funded` | 3 | 1 | 1 | 65,724 |
| `--window-pressure alternate-before` | 3 | 0 | 2 | 164,036 |
| `--window-pressure history` | 2 | 0 | 2 | 164,036 |

Each grant matched the receiver's net charge increase. The first 64 KiB
file needed 188 bytes of tables. With 256 entries resident, the receiver
reused its tables and replaced a 4 KiB file. In the window check, the
owner refused to evict a 96 KiB entry for a repeated 32 KiB request.
The larger request qualified for a grant. In the separate
`--replacement hot-scan-stats` check, the Pool and dataset recorded 256
scan bypasses and zero events in all four pressure counters.

### Count scan bypasses

Run `run.py --replacement hot-scan-stats` for the [full hot set](#scan-a-full-hot-set).
The Pool and active dataset reported 256 `scan_bypasses` and 256
`refused_fills` in both text and JSON. Neither count changed when the
original files hit or when the new set took their place. Reimport reset
both totals. In the separate `--pool-payload` check, a third dataset
reached the Pool limit. The owner refused one fill with zero bypasses.

### Keep dataset activity after releasing the last copy

Run `run.py TIDEFSCTL SCRATCH --replacement last-close` in a private
runtime. Closing the last handle to the unlinked file returns its cache
charge. The root dataset still shows one hit and one invalidation under
`uncharged_activity` in JSON and `uncharged activity` in text. It has no
charge row or history row. Export and reimport to check the reset.

Use `--replacement last-close-activity-before` with
`tidefs/tidefs@9dba62a3c0` to reproduce the missing dataset counters.

### Close an unlinked file

Run `--replacement last-close-before` with the release CLI at
`tidefs/tidefs@2605ae933` and `--replacement last-close` with the fix.
Open a 64 KiB file twice on a writable `noatime` mount. Read through one
handle, unlink the file and close that handle. Check that the name is
gone and the remaining reader has zero links. Drop clean kernel pages
and check the bytes and one 64 KiB owner hit through that reader.

After the final close, allow up to three seconds for FUSE to deliver
`RELEASE`. The old owner reported zero invalidations and retained 65,724
bytes. With the fix, `pool status` reported one invalidation and zero
retained bytes. Both runs checked that the file stayed absent on reimport.

### Reread after a range copy

Run `range-copy-cache.py CLI SCRATCH` in a private runtime. The fixture
opens a writable `noatime` mount, warms two files, and checks that Linux
sends reads to the owner after dropping clean client pages. It copies
4 KiB between the open files without a remount. The source must still
hit, and the destination must miss and return the new bytes. The
fixture checks both files again after read-only reimport.

On Linux `7.0.0-44-generic`, `tidefs/tidefs@09d990e835` and the
candidate both reported one invalidation, one source hit, and one
destination miss after the copy. A separate adapter test injects an
error reopening the copied destination for dirty-mirror reconciliation.
The old code reads `old!` after publication; the fix reads `new!` and
prevents a pending read from reinstalling `old!`. A zero-byte or
rejected copy leaves the cached data alone. The broader adapter suite
had 21 failures; rerunning those exact tests without the change
reproduced all 21. This check does not measure throughput.

### Reread after overwrites

After 1,024 overwrites, the owner spent less time per cache probe in
both build orders. The application took longer in both. The owner checks
the newest overlapping write first. A whole-inode check can stop at the
last write, but a disjoint range can still require the entire list.

Use `--replacement read-fences` with the release CLI at
`tidefs/tidefs@8a4540203` and the new build. Reverse the order on run 2.
On a writable `noatime` mount, overwrite the same 4 KiB page and stop at
the counts below. The owner folds the range list into a single inode
generation when it exceeds 1,024 entries. Sync and warm the file before
each batch. Request `POSIX_FADV_DONTNEED` before each of 1,024 reads.
Check the bytes, sparse extension, truncate and reimport.

Divide `hit_probe_ns` by the observed hit count: the kernel need not
drop the page. Here all 1,024 reads in each batch reached the owner
and hit the cache. Application time includes the advice and byte checks.

| Run | Build | Overwrites | Probe ns per hit | Application ms per batch |
|---:|---|---:|---:|---:|
| 1 | Before | 0 | 1,846 | 86.156 |
| 1 | Before | 1 | 2,088 | 88.645 |
| 1 | Before | 1,024 | 3,575 | 83.492 |
| 1 | Before | 1,025 | 2,265 | 90.460 |
| 1 | After | 0 | 5,102 | 159.115 |
| 1 | After | 1 | 3,038 | 133.816 |
| 1 | After | 1,024 | 2,649 | 127.826 |
| 1 | After | 1,025 | 3,885 | 155.862 |
| 2 | Before | 0 | 2,578 | 124.891 |
| 2 | Before | 1 | 3,160 | 140.963 |
| 2 | Before | 1,024 | 5,874 | 143.502 |
| 2 | Before | 1,025 | 3,137 | 157.270 |
| 2 | After | 0 | 3,898 | 145.815 |
| 2 | After | 1 | 2,594 | 134.109 |
| 2 | After | 1,024 | 4,280 | 146.716 |
| 2 | After | 1,025 | 3,536 | 142.390 |

### Guard the read generation and payload together

Run `run.py --replacement read-fences` with the release CLI at
`tidefs/tidefs@35785d331` and the build with one read-cache guard. Use
an ABBA order on the same nine-vCPU Linux 6.8.0-147 guest. Each batch
reads a warm 4 KiB file 1,024 times after `POSIX_FADV_DONTNEED`. All
reads reached the owner and hit the cache. Application time includes
that advice and byte checks. The median owner probe across the eight
batches per build fell from 1.748 to 1.669 µs. Median application time
was 83.629 ms before and 84.299 ms after. This is not a throughput win.

| Sequence | Build | Prior overwrites | Probe ns per hit | Application ms per batch |
|---:|---|---:|---:|---:|
| 1 | Before | 0 | 1,797 | 85.330 |
| 1 | Before | 1 | 1,950 | 82.790 |
| 1 | Before | 1,024 | 1,806 | 84.854 |
| 1 | Before | 1,025 | 1,928 | 86.185 |
| 2 | After | 0 | 1,580 | 85.222 |
| 2 | After | 1 | 1,555 | 80.738 |
| 2 | After | 1,024 | 1,765 | 82.349 |
| 2 | After | 1,025 | 1,690 | 84.069 |
| 3 | After | 0 | 1,647 | 83.672 |
| 3 | After | 1 | 1,641 | 84.530 |
| 3 | After | 1,024 | 1,771 | 90.713 |
| 3 | After | 1,025 | 1,704 | 86.107 |
| 4 | Before | 0 | 1,627 | 80.571 |
| 4 | Before | 1 | 1,685 | 83.733 |
| 4 | Before | 1,024 | 1,700 | 81.153 |
| 4 | Before | 1,025 | 1,688 | 83.524 |

Each mounted run checked overwrite, sparse extension, truncate, and
exact bytes after reimport. The candidate also passed
`--rollback-observations below-limit` and `--replacement last-close`.
The focused cache and adapter tests passed (148). Clippy passed with
existing warnings. Rocq checked `CachedWholeFileRead.v`, including
rejection of a delayed fill after a newer overlapping fence.

Run `warm-reads.py` with the same binaries in ABBA order, alternating
TideFS and OpenZFS 2.2.2-0ubuntu9.5 within each invocation. Both use a
writable `noatime` mount, one sparse member, 4 KiB alignment and BLAKE3,
with OpenZFS compression off. With `DONTNEED`, each batch has 4,096
TideFS owner hits or OpenZFS ARC data hits and zero misses. The 65,536
reads per batch without `DONTNEED` bypass TideFS's owner entirely. Their
median throughput was 254,112 to 262,333 reads/s, versus 97,118 and
102,944 reads/s for OpenZFS. Those batches do not measure owner latency.
The table reports each `DONTNEED` batch as reads/s / pread p95 in µs.

| Sequence | TideFS build | TideFS batches | OpenZFS batches |
|---:|---|---|---|
| 1 | Before | 12,077 / 89.68; 11,701 / 90.68; 11,709 / 90.48; 11,799 / 92.17 | 82,309 / 19.81; 81,951 / 17.87; 94,343 / 19.00; 102,039 / 7.67 |
| 2 | After | 11,804 / 91.08; 11,879 / 91.79; 11,033 / 94.94; 12,083 / 87.42 | 85,266 / 20.43; 89,622 / 16.78; 88,295 / 20.00; 88,043 / 20.01 |
| 3 | After | 12,236 / 88.02; 10,695 / 98.97; 10,878 / 96.08; 11,317 / 94.11 | 97,182 / 18.71; 95,399 / 19.27; 98,649 / 8.15; 101,714 / 7.68 |
| 4 | Before | 11,892 / 85.91; 11,691 / 89.98; 12,185 / 89.11; 11,498 / 96.87 | 88,210 / 16.85; 91,158 / 13.72; 87,604 / 20.03; 89,924 / 19.80 |

Across eight owner-hit batches per build, TideFS went from 11,754 to
11,561 reads/s and from 90.23 to 92.95 µs p95. OpenZFS went from
89,067 to 92,511 reads/s and from 18.44 to 18.99 µs p95 in the
respective series. The guard prevents obsolete admissions and removes
one lock acquisition, but these runs do not establish an application
speedup. This test does not compare the clustered path or Ceph.

### Bound pending read-cache fills

The build with fill tickets replaces the per-inode write-history maps
with 16 slots per mount. Cache hits no longer look up write generations.
A full slot table skips admission without blocking the read. A write
revokes that inode's pending fills; rollback revokes the mount's fills.
The Pool and dataset report `fill_tickets_full`, `fill_tickets_revoked`,
and the live `pending_fills` gauge. Revoked slots still count as pending
until their reads finish. The focused full-table test exercises the
adapter's read dispatch, not concurrent pressure on the kernel mount.

On one nine-vCPU Linux 6.8.0-147 guest, run `run.py --replacement
read-fences` with the release CLI at `tidefs/tidefs@828ffedca` and
`run.py --replacement read-tickets` with the candidate, in ABBA order.
Each batch makes 1,024 warm 4 KiB reads with `DONTNEED`. All reads reached
the owner and hit the cache. Application time includes the advice and
byte checks. The median owner probe was 4.196 µs before and 4.414 µs
with fill tickets. Median batch time was 164.901 ms before and 271.553 ms
after. The final series was noisy; the table includes the slow batches.

| Sequence | Build | Prior overwrites | Probe ns per hit | Application ms per batch |
|---:|---|---:|---:|---:|
| 1 | Before | 0 | 4,682 | 175.848 |
| 1 | Before | 1 | 4,189 | 174.159 |
| 1 | Before | 1,024 | 4,081 | 188.787 |
| 1 | Before | 1,025 | 4,445 | 164.998 |
| 2 | After | 0 | 4,093 | 260.750 |
| 2 | After | 1 | 59,360 | 1408.082 |
| 2 | After | 1,024 | 3,946 | 239.583 |
| 2 | After | 1,025 | 4,953 | 226.062 |
| 3 | After | 0 | 4,735 | 354.249 |
| 3 | After | 1 | 5,010 | 691.992 |
| 3 | After | 1,024 | 4,066 | 222.804 |
| 3 | After | 1,025 | 4,006 | 282.356 |
| 4 | Before | 0 | 3,913 | 143.655 |
| 4 | Before | 1 | 4,545 | 164.804 |
| 4 | Before | 1,024 | 3,458 | 141.986 |
| 4 | Before | 1,025 | 4,203 | 160.154 |

The mounted runs checked overwrite, sparse extension, truncate, exact
reimport bytes and idle Pool/dataset counters in text and JSON. The
candidate passed `--rollback-observations below-limit` (live rollback
and exact reopen) and `--replacement last-close` (orphan data lifetime).
The 152 focused cache and adapter tests passed. Clippy passed with
existing warnings. Rocq checked `CachedWholeFileRead.v`, including
revocation, slot reuse and isolation from unrelated writes.

Run `warm-reads.py` with the same binaries in ABBA order. Alternate
TideFS and OpenZFS 2.2.2-0ubuntu9.5 within each invocation. Both use a
writable `noatime` mount, one sparse member, 4 KiB alignment and BLAKE3,
with OpenZFS compression off. With `DONTNEED`, each batch has 4,096
TideFS owner hits or OpenZFS ARC data hits and zero misses. The table
reports each batch as reads/s / pread p95 in µs.

| Sequence | TideFS build | TideFS batches | OpenZFS batches |
|---:|---|---|---|
| 1 | Before | 7,394 / 187.39; 6,800 / 230.61; 6,482 / 223.99; 6,714 / 225.75 | 50,903 / 30.19; 47,681 / 25.61; 77,132 / 14.14; 75,421 / 15.22 |
| 2 | After | 8,814 / 144.43; 5,164 / 163.13; 8,598 / 158.30; 6,697 / 196.13 | 71,337 / 17.59; 78,342 / 16.48; 49,943 / 25.68; 86,156 / 10.93 |
| 3 | After | 2,328 / 865.24; 4,440 / 365.80; 3,037 / 445.36; 4,400 / 364.51 | 72,257 / 13.49; 72,682 / 15.49; 25,914 / 46.09; 26,626 / 43.95 |
| 4 | Before | 5,101 / 256.72; 5,122 / 271.65; 3,349 / 606.05; 4,148 / 394.21 | 46,242 / 33.45; 67,868 / 19.63; 31,904 / 32.68; 31,444 / 33.04 |

TideFS owner-read medians were 5,802 reads/s and 243.67 µs p95 before,
and 4,802 reads/s and 280.32 µs after. OpenZFS medians in those series
were 49,292 reads/s and 27.90 µs, then 71,797 reads/s and 17.03 µs.
Within the candidate series alone, TideFS batches ranged from 2,328 to
8,814 reads/s and OpenZFS batches from 25,914 to 86,156 reads/s.
An earlier run, before separating ordinary close from fill revocation,
showed the opposite TideFS direction (9,736 to 10,769 reads/s) on the
same guest. These runs do not establish a performance gain or isolate a
regression. They verify the memory bound and coherence change, not OpenZFS
parity. The batches without `DONTNEED` bypassed the TideFS owner, so they
do not measure the change. This is not a clustered comparison.

### Admit whole files using size from the read

Run `warm-reads.py --cycle whole-fills` with the release CLI at
`tidefs/tidefs@e33e1a1de` and the candidate in ABBA order. Use the same
nine-vCPU Linux 6.8.0-147 guest. Alternate writable `noatime` TideFS
and OpenZFS 2.2.2-0ubuntu9.5 on equivalent sparse members with 4 KiB
alignment, BLAKE3, and no OpenZFS compression. Each batch reads 32
files of 4,113–4,144 bytes with descriptors open before timing. Each
`pread` requests 12 KiB, checks the exact short reply, and follows
`POSIX_FADV_DONTNEED`. File creation and sync are outside the timed
batch. Check that the first batch reaches the TideFS owner and fills
32 whole files and that the second reaches the owner and hits all 32.
OpenZFS may serve the first batch from its ARC; this is not a cold
media comparison.

Each entry is reads/s / pread p95 in µs. Throughput includes the advice
and byte checks. The latency measure covers only `pread`.

| Sequence | TideFS build | Read | TideFS batches | OpenZFS batches |
|---:|---|---|---|---|
| 1 | Before | First | 4,053 / 344.50; 3,698 / 380.93; 3,529 / 384.75; 3,870 / 452.85 | 22,213 / 59.27; 31,161 / 34.07; 38,439 / 40.38; 29,994 / 47.26 |
| 1 | Before | Warm | 6,691 / 199.94; 7,469 / 126.63; 7,385 / 189.48; 5,602 / 205.31 | 22,796 / 40.75; 20,853 / 73.56; 21,711 / 52.45; 25,746 / 56.34 |
| 2 | After | First | 3,648 / 298.89; 2,513 / 335.78; 3,078 / 333.40; 3,170 / 338.94 | 21,726 / 38.57; 15,049 / 89.68; 14,146 / 65.64; 18,032 / 57.08 |
| 2 | After | Warm | 7,016 / 203.60; 6,123 / 252.16; 6,542 / 125.16; 5,881 / 173.74 | 18,573 / 74.47; 14,122 / 94.66; 11,306 / 86.58; 16,337 / 61.67 |
| 3 | After | First | 2,455 / 646.53; 2,212 / 520.44; 1,138 / 3711.44; 2,371 / 469.55 | 7,457 / 163.90; 13,744 / 78.42; 6,246 / 131.34; 12,368 / 90.29 |
| 3 | After | Warm | 6,784 / 147.11; 3,715 / 295.82; 2,751 / 405.84; 3,538 / 292.25 | 11,266 / 120.54; 10,840 / 104.86; 8,320 / 101.14; 9,499 / 164.26 |
| 4 | Before | First | 1,649 / 908.65; 2,614 / 496.09; 1,989 / 978.10; 2,311 / 479.04 | 7,165 / 147.70; 7,420 / 170.18; 10,206 / 101.72; 14,321 / 128.65 |
| 4 | Before | Warm | 4,001 / 214.08; 4,222 / 237.31; 4,022 / 239.29; 4,938 / 195.47 | 12,576 / 77.19; 14,875 / 70.43; 10,026 / 100.08; 8,873 / 142.04 |

Across eight first-read batches per build, TideFS changed from 3,072 to
2,484 reads/s, at 465.94 to 404.25 µs p95. OpenZFS changed from 18,267
to 13,945 reads/s, at 80.49 to 84.05 µs p95. Warm TideFS hit throughput
changed from 5,270 to 6,002 reads/s, at 202.63 to 227.88 µs p95. That
hit path did not change. Both references varied across runs; this does
not isolate a performance effect of the removed metadata lookup.

The candidate passed the mounted `--replacement read-tickets` and
`--rollback-observations below-limit` checks. It preserved exact bytes
after overwrite, sparse extension, truncate, rollback, and reimport.
The 24 focused filesystem and 152 adapter tests passed. Clippy passed
with existing warnings. Rocq checked `CachedWholeFileRead.v`, including
rejection of partial prefixes and revoked fills.

### Count forgotten inode numbers

Run `--replacement file-history-loss-before` with the release CLI at
`tidefs/tidefs@4757136c7` and `--replacement file-history-loss` with the
paired history. Read two files in the same group of 64 inode numbers.
Read files whose inode numbers are 1,024 and 512 higher than the first,
in that order. Keep the four files open and read 256 more files of 8 KiB
each. Compare `file_history_losses` in the Pool and dataset counters
in both `pool status` formats. Check that reimport resets the count.

The old build forgot both numbers on the third eviction. The paired
history kept them until the fourth eviction brought in a third group.
Both builds kept 256 resident files, made no attempts to expand and
refused no fills.

### Reread files with distant inode numbers

In both run orders, the paired history reduced `file_history_losses`
from 2,560 to zero across four passes. The old owner missed on all
four passes. The new owner hit 256 files on the second pass and all
768 on each of the next two. The history still used 256 bytes for its
tags and bitmaps. Retaining 512 more files raised the charge for file
data and tables from 2,120,208 to 6,341,648 bytes. The dataset limit
stayed at 16 MiB. Elapsed time fell in the first run and rose in the
second, so these runs don't establish a speedup.

Use `--replacement sparse-rotation-before` with the release CLI at
`tidefs/tidefs@4757136c7` and `--replacement sparse-rotation` with the
paired history. Reverse the order on run 2. Read three runs of 256
files of 8 KiB each on a writable mount. The starting inode numbers
are 1,024 apart. Keep all 768 readers open. The timer includes advice
to drop clean kernel pages, reads and byte comparisons. After each
pass, compare the Pool and dataset counters and charges. Export and
reimport to check the reset.

| Build | Run | First pass ms | Return ms | Third pass ms | Fourth pass ms | Total ms |
|---|---:|---:|---:|---:|---:|---:|
| Before | 1 | 366.215 | 308.578 | 246.850 | 251.377 | 1173.021 |
| After | 1 | 221.092 | 239.582 | 139.283 | 118.416 | 718.373 |
| Before | 2 | 258.995 | 249.740 | 246.429 | 198.844 | 954.008 |
| After | 2 | 466.762 | 656.267 | 573.344 | 185.368 | 1881.740 |

### Check slot decisions

Run the [512-file rotation](#reread-512-small-files) with `--replacement
slot-stats` and `--replacement slot-fallback`. Both checks compare the
Pool totals with the dataset counters in `pool status` text and JSON.
Check the reset after reimport, then read three files to check the new
dataset row. It first appears when the owner charges space.

| Mode | Bytes per file | Resident files after four passes | `slot_expansions` | `slot_fallbacks` | `refused_fills` |
|---|---:|---:|---:|---:|---:|
| `slot-stats` | 8,192 | 512 | 256 | 0 | 0 |
| `slot-fallback-before` | 65,408 | 256 | 0 | 1,530 | 0 |
| `slot-fallback` | 65,408 | 256 | 0 | 1,536 | 0 |

The larger files and tables used 16,767,504 bytes of the 16 MiB dataset
limit. Inodes 2 through 513 span nine groups of 64. With eight history
slots at `tidefs/tidefs@422578c4c`, the first group displaced evidence
for the last two files. With 16 slots the owner recognized all 512
returns on each pass. Neither build could fund another file. Both
replaced 512 files per return pass.

### Reread 1,024 small files

On the third and fourth passes the owner served all 1,024 files from
cache, up from zero. The first pass retained 256 files on both builds.
On the second pass the new build added 768 files, hit the other 256
and evicted none. The charge rose from 2,120,208 to 8,480,784 bytes,
including 92,176 bytes of tables at full occupancy. The dataset limit
stayed at 16 MiB. The longer history adds 128 bytes of fixed storage
per cache, separate from the charge for file data and tables.

Set the soft file descriptor limit above 1,024 (`ulimit -Sn 4096` in
these runs). Use `--replacement long-rotation-before` with the release
CLI at `tidefs/tidefs@422578c4c` and `--replacement long-rotation` with
the new build. Reverse the order on run 2. Follow the [512-file
procedure](#reread-512-small-files) with 1,024 files of 8 KiB each.
The timing includes advice to drop clean pages, reads and byte checks.
Both early passes took longer with the new build in both runs. The last
two passes more than made up the difference in this workload.

| Build | Run | First pass ms | Return ms | Third pass ms | Fourth pass ms | Total ms |
|---|---:|---:|---:|---:|---:|---:|
| Before | 1 | 213.446 | 213.870 | 434.507 | 247.153 | 1108.976 |
| After | 1 | 231.369 | 218.007 | 156.822 | 114.772 | 720.969 |
| Before | 2 | 256.459 | 217.230 | 224.277 | 211.040 | 909.007 |
| After | 2 | 298.177 | 266.467 | 113.977 | 112.358 | 790.979 |

### Reread 512 small files

On the third and fourth passes, the owner served all 512 files from
cache, up from zero. Both builds retained 256 files on the first pass,
including 23,056 bytes of tables in a total charge of 2,120,208 bytes.
On the second pass the new build admitted the returning 256 files,
hit the other 256 and evicted none. The charge rose to 4,240,400 bytes,
including 46,096 bytes of tables. The dataset limit stayed at 16 MiB.
The grouped and interleaved [mixed scans](#scan-a-mixed-cache) stayed
at 256 entries. Both hit all 224 hot files and all 256 new files on reuse.

Run `run.py --replacement returning-before` on `tidefs/tidefs@b48cc6f7a`
and `run.py --replacement returning` on the new build. Reverse the order
on run 2. Keep the 512 files of 8 KiB open on a writable mount. Drop clean
pages before each read, compare the bytes and check Pool and dataset
accounting after each pass. Export, reimport and check for an empty cache.

| Build | Run | First pass ms | Return ms | Third pass ms | Fourth pass ms | Total ms |
|---|---:|---:|---:|---:|---:|---:|
| Before | 1 | 389.109 | 427.156 | 434.805 | 446.734 | 1697.804 |
| After | 1 | 3016.146 | 1768.825 | 263.285 | 191.932 | 5240.188 |
| Before | 2 | 682.576 | 268.226 | 295.465 | 281.718 | 1527.985 |
| After | 2 | 388.394 | 220.031 | 188.740 | 165.174 | 962.339 |

The last two passes took less time in both runs. The first two passes
on the new build varied enough to reverse the total-time comparison.
These runs don't establish an end-to-end speedup.

### Switch working sets after a scan

After the interleaved scan, the owner served all 256 files on first
reuse of the new set, up from 225. It avoided 31 refills of 8 KiB each.
Both layouts kept all 224 hot rereads. The first control run took over
six seconds and the other runs took under a second. The hit counts
repeated in both build orders. The timings don't establish a speedup.

Follow the [mixed cache procedure](#scan-a-mixed-cache). For the
interleaved order, use `--replacement mixed-scan-interleaved-old-turn`
at `tidefs/tidefs@93635040f` and `--replacement mixed-scan-interleaved`
on the new build. For the grouped order use `--replacement mixed-scan`
on both builds. Reverse build order on run 2.

| Order | Build | Run | Fill ms | First reuse ms | Second reuse ms | Scan ms | Original set ms | New set ms | New reuse ms | Final pass ms | Total ms |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Interleaved | Before | 1 | 96.234 | 49.210 | 50.229 | 542.088 | 698.080 | 2785.288 | 1077.541 | 747.770 | 6046.440 |
| Interleaved | After | 1 | 174.748 | 48.566 | 52.232 | 111.933 | 55.152 | 123.906 | 86.582 | 61.609 | 714.729 |
| Interleaved | Before | 2 | 124.346 | 52.538 | 35.848 | 116.212 | 63.024 | 122.606 | 80.996 | 94.231 | 689.799 |
| Interleaved | After | 2 | 135.015 | 56.935 | 42.482 | 314.107 | 38.253 | 93.816 | 81.992 | 47.522 | 810.122 |
| Grouped | Before | 1 | 152.538 | 79.052 | 57.416 | 89.166 | 46.297 | 117.330 | 47.907 | 61.734 | 651.440 |
| Grouped | After | 1 | 109.811 | 42.455 | 55.925 | 103.753 | 38.984 | 97.261 | 57.839 | 56.090 | 562.119 |
| Grouped | Before | 2 | 163.677 | 60.295 | 44.620 | 128.593 | 69.423 | 166.250 | 50.083 | 44.518 | 727.459 |
| Grouped | After | 2 | 106.913 | 73.429 | 59.568 | 152.747 | 89.574 | 155.291 | 78.896 | 65.251 | 781.669 |

### Scan a mixed cache

At `tidefs/tidefs@aa093e72d`, the owner served all 224 reused files
from cache after a scan of 256 new files, up from zero. It skipped 192 fills and admitted 64 during
the scan. When the workload switched to the new set, the owner admitted
all 256 files. In the interleaved layout, the eviction queue kept some
originals longer than the first new fills. The next pass hit 225 of 256
files instead of 256. The final pass hit all 256 in both layouts.

Use the [full hot set procedure](#scan-a-full-hot-set) with 256 files
of 8 KiB per set. For `run.py --replacement mixed-scan`, reuse the first
224 files twice before the scan. For `--replacement mixed-scan-interleaved`,
reuse seven of each eight files twice. Read those same 224 files after
the scan, then make three passes over the new set. Append `-before` to
each mode on `tidefs/tidefs@da438dc2a` and reverse build order in run 2.
The grouped control had one long scan and one long final pass. Compare
individual passes and hit counts as well as total time.

| Order | Build | Run | Fill ms | First reuse ms | Second reuse ms | Scan ms | Original set ms | New set ms | New reuse ms | Final pass ms | Total ms |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Grouped | Before | 1 | 70.361 | 27.256 | 24.865 | 64.022 | 51.856 | 57.124 | 29.805 | 165.433 | 490.723 |
| Grouped | After | 1 | 61.501 | 25.790 | 26.445 | 62.223 | 28.926 | 61.212 | 30.101 | 36.485 | 332.683 |
| Grouped | Before | 2 | 80.149 | 35.325 | 35.381 | 195.098 | 51.177 | 56.157 | 27.600 | 27.692 | 508.579 |
| Grouped | After | 2 | 68.346 | 30.951 | 30.293 | 77.820 | 26.093 | 63.015 | 31.094 | 36.610 | 364.223 |
| Interleaved | Before | 1 | 58.803 | 30.022 | 30.622 | 57.266 | 67.493 | 58.358 | 28.471 | 27.721 | 358.754 |
| Interleaved | After | 1 | 58.402 | 23.133 | 21.771 | 53.014 | 23.695 | 52.033 | 30.570 | 24.343 | 286.961 |
| Interleaved | Before | 2 | 59.731 | 28.519 | 28.294 | 55.695 | 51.213 | 61.195 | 33.646 | 30.039 | 348.333 |
| Interleaved | After | 2 | 53.792 | 20.713 | 29.137 | 56.379 | 23.536 | 56.921 | 30.144 | 24.246 | 294.868 |

### Scan at the byte limit

A scan of 127 new files evicted all 127 hot files at
`tidefs/tidefs@059740f07`. With byte-limit protection, the owner kept
the hot set and served all 127 original reads from cache. On the next
pass the owner admitted all 127 competing files. The Pool and dataset
reported 127 scan bypasses and the charge stayed at 16,657,680 bytes.

Use the [full hot set procedure](#scan-a-full-hot-set) with
`run.py --replacement byte-scan-before` on the old build and
`run.py --replacement byte-scan` on the new build. Each set has 127
files of 128 KiB. The next file would put the payload and tables over
the mount's 16 MiB limit with 128 entry slots still free after insertion.
Run the builds in reverse order for the second pair.

| Build | Run | Fill ms | First reuse ms | Second reuse ms | Scan ms | Original set ms | New set ms | New reuse ms | Total ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Before | 1 | 185.359 | 97.696 | 83.921 | 182.966 | 201.136 | 210.239 | 111.351 | 1072.668 |
| After | 1 | 218.553 | 93.160 | 101.819 | 186.819 | 101.445 | 221.630 | 88.964 | 1012.391 |
| Before | 2 | 196.545 | 90.015 | 171.785 | 223.014 | 190.044 | 205.349 | 101.950 | 1178.702 |
| After | 2 | 216.163 | 99.055 | 111.474 | 182.737 | 101.548 | 189.770 | 92.284 | 993.032 |

### Scan a full hot set

With `run.py --replacement hot-scan-before` at `tidefs/tidefs@735270a5d`,
a scan of 256 new files evicted all 256 hot files. With `--replacement
hot-scan`, the owner skipped all 256 fills. The next pass over the
original files hit 256 times, up from zero. The owner then admitted all
256 new files and served all of them from cache on reuse.

Keep both sets of 8 KiB files open on a writable mount. Drop clean Linux
pages before each read, compare the bytes and check Pool status after
each pass. Two reuse passes give the original 2 MiB of payload two
chances. Check that the scan preserves the payload and table sizes and
that the files survive reimport. Reverse build order on the second run.
Times include page drops and byte checks, but exclude setup, status and
reimport. This compares TideFS builds, not filesystems.

| Build | Run | Fill ms | First reuse ms | Second reuse ms | Scan ms | Original set ms | New set ms | New reuse ms | Total ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Before | 1 | 79.500 | 40.322 | 52.548 | 71.680 | 69.354 | 70.620 | 45.697 | 429.721 |
| After | 1 | 83.673 | 39.006 | 34.046 | 59.444 | 30.525 | 64.342 | 29.945 | 340.981 |
| Before | 2 | 63.932 | 36.027 | 32.209 | 57.494 | 58.045 | 128.815 | 33.646 | 410.169 |
| After | 2 | 65.381 | 40.632 | 32.909 | 66.394 | 30.688 | 139.058 | 32.201 | 407.263 |

### Isolate payload retention

A private build from `tidefs/tidefs@622977df6` bypassed only the FUSE
adapter's clean payload cache in one arm. Both arms reserved the reader's
host slot and retained inode metadata. The independent writer bypassed
retention in both arms. The test read the same 64 KiB file, verified that
its Linux file pages were absent before each read, and recovered the
writer's exact final synced bytes after owner kill and reopen.

Three untraced pairs used 1,200 ms writer slots. No writer missed a slot.
Read service p95 fell in two pairs; both read and writer offered p95 fell
in one pair. Adding the first fill and reader export to combined offered
wait, the bypass and retention times were 7.73 and 9.12 s, 5.27 and 4.91 s,
and 5.83 and 4.42 s. Export measures the whole reader shutdown, not cache
eviction alone. An initial run stopped on a retryable `owner_busy` status
check and is not included. The rerun allowed bounded retries only for
status checks outside the timed workload and needed none.

A separate traced pair used 600 ms writer slots and counted 420 member
positioned reads with bypass and 100 with retention during the repeat
wave. These are syscalls, not media reads. Guest CPU steal ranged from
16–28% in the untraced pairs. The results show less member-read work with
inode retention held fixed, but do not establish reliable payback or
qualify a policy change.

Result log SHA-256:
`80017454f1294e94a7945a1d57510a93be800bae266c9d525c422bf5890e4e2b`.

#### Share one Pool owner with the synced writer

Run `same-pool-payback.py` in the same private namespace with the
archived payload-bypass build from `tidefs/tidefs@622977df6`. The runner
checks its checksum. It compares inode retention alone with inode and
payload retention, with one host slot in both arms. One mounted owner
and one file-backed raw member serve both files. Each arm reads the
same 64 KiB file 48 times after checking that its Linux pages are
absent, and offers 24 separate 4 KiB overwrites with full `fsync` at
600 ms intervals. It kills the owner after the wave and imports
read-only to verify both files.

Four alternating timing pairs on Linux `7.0.0-44-generic` missed no read
or write slots. Both p95 values improved in both windows of all four
pairs. The medians below are across run p95 values and include queueing
from the offered time.

| Window | Reader p95, inode only / with payload | Writer p95, inode only / with payload |
| --- | ---: | ---: |
| First | 1.22 / 0.62 ms | 19.09 / 18.16 ms |
| Second | 1.26 / 0.63 ms | 19.07 / 18.12 ms |

Combined offered wait, including initial fill and owner-kill teardown,
fell in all four pairs, by 8–15%. The separate traced pair counted 48
FUSE READs in each arm and 3,332 versus 2,996 member preads without and
with payload retention, including the writer's I/O. These are calls,
not physical reads. All eight timed reopens were exact. This fixture
does not measure clean export or cache eviction, pressure across more
files, or power loss. Keep the current policy; the result supports a
bounded repeat under pressure, not wider admission.

Result log SHA-256:
`1d145b7356bacd75429608ba00d94540048a656444518500121a4d7625fa406d`.

#### Invalidate the retained file between windows

Add `--invalidate` to the same runner. Between the two offered windows,
it overwrites and syncs the first 4 KiB of the reader's file through a
second descriptor. The warmed payload charge must drop to zero before
the second window. The original descriptor must then read the updated
bytes, and the retention arm must refill its charge. This variant times
clean export rather than killing the owner. It charges the initial fill,
synced edit, offered read and write wait (including the first refill), and
export once each.

Four alternating timing pairs missed no slots and verified both files on
all eight read-only reopens. Payload retention improved reader p95 in
all eight windows and writer p95 in seven. Both p95 values improved in
both windows in three of four pairs. Charged wait fell 2.7–6.1% across
the four pairs. Median clean export took about 853 ms in each arm, and
includes whole-Pool shutdown. A separate traced pair counted 48 FUSE
READs in each arm and 3,337 versus 3,062 member preads without and with
payload retention, including the writer's I/O.

This checks one observed invalidation and refill, not capacity eviction,
repeated edits, or a recovery cut. With a writer-tail regression in one
window, it does not qualify wider admission. Result log SHA-256:
`a5833e32d9c727b53a3d5c398a6abb48734b3fe5ee41362a108b6cc413ae3be9`.

#### Evict a file at the existing dataset byte limit

Use `--capacity` with the same runner and private build. Between the two
offered windows, read 171 files in the same dataset. The warm 64 KiB
reader, an unread-since-fill 80 KiB witness, and 169 distinct 96 KiB files
leave 16 KiB free under the existing 16 MiB limit. The final 80 KiB fill
keeps the charge unchanged. Rereading the witness at the first offer of
the second window returns the exact bytes and reduces the charge by
16 KiB: the refill replaced a 96 KiB entry. The two charge observations
distinguish eviction of the witness from bypass of the final fill, or
eviction of the warm reader instead. The bypass arm retains zero payload.

In four alternating timing pairs, retention lowered reader p95 in all
eight windows, but raised synced-writer p95 in five. No requests missed
their slots. All eight read-only imports after clean export matched the
reader, writer, and 171 pressure files. Combined offered wait plus initial
fill, pressure reads, and clean export fell by 1.4% in one pair and
rose by 0.7–3.1% in the others. A separate traced pair counted 219 FUSE
READs in each arm and 3,987 versus 4,111 member preads without and with
retention, including writer and other daemon work. This count does not
measure physical reads or isolate the cost of eviction.

The pressure reads ran between offered waves, not concurrently with the
writer. The test verifies two replacements at the byte limit, not a
sustained churn workload. A warm-reader win does not justify wider
admission when the charged workload and writer tail regress. Keep the
current policy. Result log SHA-256:
`c85411697ff721b4302eae7552689400d2a0e6de14e39bfcdb20449c4d6d6df8`.

### Measure retention with resident Linux file pages

The existing host slot cut cold-page reader p95, but the resident-page
workload did not establish incremental payback. In the separate traced
resident pair, none of the repeat reads reached the daemon as a FUSE READ.

Use the same private namespace command with
`--pages both --writer-interval-ms 600 --pairs 3`. The initial fill in
all arms checks that Linux file pages are absent. In the repeat wave,
`mincore` verifies that they are either all absent after eviction (`cold`)
or all resident without eviction (`resident`). Both policies within a
pair use the same offered read and synced write schedules. The writer
never has a host slot. A host slot changes both daemon caches; this is not
a payload-only comparison. Use `--pairs 1 --trace` for a separate diagnostic.

The unmodified release CLI at `tidefs/tidefs@583561c5a` ran on Linux
`7.0.0-44-generic`. All 12 untraced arms served 48 exact reads and 24
writes with `fsync`; neither queue missed a slot. The writer reopened
after owner kill with the exact final bytes. Wave drain was about 14.10 s
in every arm, set by the offers, and reader export medians were 565–566 ms.
The wait total includes initial fill and excludes the separately timed export.

| Linux pages | Reader slot | Reader offered p95 (µs) | Writer offered p95 (ms) | Combined wait incl. fill (ms) |
| --- | --- | ---: | ---: | ---: |
| Cold | Bypassed | 798 | 11.52 | 279.43 |
| Cold | Reserved | 497 | 11.98 | 269.11 |
| Resident | Bypassed | 316 | 11.77 | 257.43 |
| Resident | Reserved | 293 | 11.86 | 258.91 |

Each cell is the median of three runs. Cold read offered p95 improved in
all three pairs; resident read offered p95 improved in only one. Resident
combined wait including fill and reader export fell in two pairs and rose
in one. The resident comparisons do not support widening admission.

| Linux pages | FUSE READ requests, bypass / reserve | Member preads, bypass / reserve |
| --- | ---: | ---: |
| Cold | 48 / 48 | 849 / 532 |
| Resident | 0 / 0 | 532 / 532 |

Count FUSE READ from the opcode in the first eight bytes the daemon reads
from `/dev/fuse`. The 532 member preads in each resident arm were not
accompanied by any FUSE requests in the trace window. Do not assign those
calls to the offered reads or count them as physical media operations.
This result does not qualify adaptive admission, other workloads, or
performance against OpenZFS or Ceph.

| Pinned artifact | SHA-256 |
| --- | --- |
| Release CLI | `dc86f9a523bdf9472843ca541bac811f9914cf91da128838c8e5e58d64a5e8f0` |
| Runner | `ef82f2b900b620ae78132cda8c7a81c7c1064bbf7812e3367cac8b69b2dc7e48` |
| Untraced runs | `bbc89fcd817c2dbc33459b50bde1a77baf4b6eee8984c729c1d4efbc42f8fa4f` |
| Separate traced comparison | `b200e4794cd3f003c1b07e90431b4f5b47cf2b28070408d99750655fd09b6473` |

### Check payback when Linux page residency changes

Run the same comparison with `--pages transition --writer-interval-ms 600
--pairs 4`. The first measured window has 24 cold reads; the second has
12 cold and 12 resident reads. Both windows offer 12 full writer `fsync`
operations on a separate singleton on the same host. `mincore` checks
residency before each read. The JSON reports offered-to-completion p95
for each class and sums wait, charging the initial fill in the first
window and reader export in the second. Export includes whole-reader
shutdown, not just eviction.

On Linux `7.0.0-44-generic`, release build `tidefs/tidefs@583561c5a`
completed four alternating timed pairs with no missed read or write
slots. The reader returned exact bytes on every offer, and all eight
writers recovered their final synced bytes after owner kill. Retention
lowered read p95 in both windows of all four pairs, but no pair reduced
both read and writer p95 in both windows. Charged wait fell in two cold
windows and all four mixed windows. A separate traced pair counted 36
FUSE READs in each arm and 765 versus 532 member preads without and with
retention. The pread counts include other daemon work; they are not
physical reads or timed-run results.

The host slot changes both inode and payload retention. This does not
isolate either cache or test volumes sharing a Pool owner. It does show
why an adaptive cache cannot count every application read as work it can
save, or use lower read p95 to excuse slower synced writes. Keep the
existing policy. Log SHA-256:
`90736d10efea6a790294bc297f42f0461357da385b98779f29a4f8efec6a3a60`.

### Measure retention after reader cgroup reclaim

On Linux `7.0.0-44-generic` with the release runtime from
`tidefs/tidefs@0e65d98443`, two runs compared reserved and bypassed
admission on the same exported singleton within each run. Each arm
mounted read-only with `noatime`. A reader in a fresh cgroup opened and
read 64 files of 64 KiB each, then repeated the reads on the same file
descriptors. The Pool owner stayed outside the cgroup. The test kept the
4 MiB working set below the Pool and dataset payload limits.

Before the repeat batch, `mincore` confirmed either 1,024 resident pages
or zero after a single 4 MiB `memory.reclaim` request on the reader's
cgroup. The reclaim arms used `swappiness=0` and did not ask the files
to drop their pages. The reader's `memory.stat` file charge was 4 MiB
after priming and zero after reclaim. No memory limit, host reclaim
setting, or admission default changed.

Each run alternated the order of the four conditions across four
rounds. The second run reversed the starting order. The table shows
medians over the four rounds as first run / repeat. The batch timer
includes the byte checks. The per-read timer covers `pread`, and neither
timer includes reclaim, EOF checks, or export.

| State before repeat | Owner slot | 64-read batch (ms) | `pread` p95 (ms) |
| --- | --- | ---: | ---: |
| Resident | Bypassed | 19.28 / 20.09 | 0.215 / 0.209 |
| Resident | Reserved | 21.81 / 18.42 | 0.250 / 0.213 |
| Reclaimed | Bypassed | 53.40 / 50.05 | 0.941 / 0.839 |
| Reclaimed | Reserved | 27.21 / 30.50 | 0.398 / 0.457 |

Retention reduced batch time and p95 in all eight reclaimed pairs.
The reserved owner reported 64 hits per reclaimed batch and retained
4,200,080 charged bytes including its table. It made no new fills in
those batches. Neither resident arm reported payload probes. Bypassed
owners did not probe their disabled cache, even when the file pages
were gone. The first-read batch medians for the reclaimed conditions
were 51.52 / 54.27 ms bypassed and 66.12 / 67.47 ms reserved, before
reclaim. The repeat result does not measure the cost of retaining the
copies over a longer workload. The guest recorded no steal ticks in
the measured repeat intervals.

All 4,096 priming and repeat reads returned exact bytes, with separate
EOF checks. Two fresh read-only imports verified 128 files and both
runs left their respective exported members unchanged. The slot changes
both inode and payload retention. This experiment measures scoped reader
reclaim, not reclaim of the owner, host-wide contention, a competing
writer, or parity with OpenZFS or CephFS. Keep the current admission
policy.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `74a1ec78687082533763200b41218d50c637e6869dfe279f5c1f581362756c6b` |
| First run | `dbc10eaa2a27a6bdbf9f6422eff342566ab4f35fbc299f30477a2d21c5849650` |
| Repeat run | `3fbce17a50167584231762dec0b15070df8161ce69c1908a107e2a177189b4a0` |

### Compare retention under a shared memory threshold

With the same Linux and release CLI as the reader-only reclaim test,
put the read-only FUSE owner and the reader in one fresh cgroup before
opening 128 files of 64 KiB each. Compare the same 8 MiB working set
with and without an owner cache slot. Import the same exported member
for each arm of a run. Within each arm, prime once and repeat three
times on the same descriptors. Check exact bytes in the batch and EOF
outside it. Keep the timed range and file order identical within each
matched round.

Set `memory.high` after the import and descriptor opens. Use 22 MiB
for the constrained arms and `max` for the control. A pilot at 32 MiB
produced no reclaim events. The timed threshold sits between the
unlimited bypass and reserved footprints on this fixture. It is not
a hard memory cap: `memory.max` stayed unlimited, and the test did
not ask Linux to drop file pages or change host pressure settings.
The slot changes both inode and payload retention.

The table shows medians of the 12 repeat batches per arm in each run.
Each cell gives the first run / repeat. Both runs alternated conditions
across four matched rounds; the second run reversed the starting order.

| `memory.high` | Owner slot | 128-read batch (ms) | `pread` p95 (ms) |
| --- | --- | ---: | ---: |
| Unlimited | Bypassed | 56.49 / 54.26 | 0.336 / 0.309 |
| Unlimited | Reserved | 61.75 / 68.50 | 0.360 / 0.403 |
| 22 MiB | Bypassed | 44.08 / 70.28 | 0.274 / 0.437 |
| 22 MiB | Reserved | 101.10 / 104.51 | 0.910 / 0.991 |

At 22 MiB, the reserved arm had higher repeat batch time and p95 in
all eight matched pairs, comparing the median of each arm's three
repeats. Median paired ratios for batch time were 1.72 and 1.42;
for p95 they were 2.32 and 2.25. The unlimited arms did not establish
a repeatable timing difference. Guest CPU steal across timed batches,
including priming, was 0.94% and 0.35%.

The unlimited arms and the constrained bypass arm had all 2,048 file
pages before each repeat, no `memory.high` events, and no owner payload
probes. Constrained retention left 433–717 file pages resident before
repeats, kept 8,400,144 bytes of owner payload and table charge, and
reported 3,067 hits across 3,072 application repeat reads. FUSE request
sizes can differ from application reads. Linux recorded 661 high events
and 49,058 file refaults in those reserved repeat batches. Those
cgroup-wide counts include any file page in the domain, not only
TideFS payload. No arm recorded an OOM event.

All 16,384 priming and repeat reads returned exact bytes. Fresh
read-only imports checked 256 files, and each exported member stayed
unchanged. Reader-only reclaim had shown a benefit when the owner was
outside the pressured group. Here the owner and reader shared the
threshold, and bypass kept the faster Linux copies resident. Keep
admission unchanged. This test does not qualify pressure behavior with
writers, other cache budgets, or parity with OpenZFS or CephFS.

| Evidence | SHA-256 |
| --- | --- |
| Release CLI | `74a1ec78687082533763200b41218d50c637e6869dfe279f5c1f581362756c6b` |
| First run | `7e3cdd11c1d04c85df331b26883dd441633c5e4f5d3737e2eab6643642e547cf` |
| Repeat run | `e181554790cc449bc5e0d497207759a64659082e36a6f605936389d52f711147` |

### Shed clean owner payload after priming

On Linux `7.0.0-44-generic`, compare three arms of the same diagnostic
build on the 128-file shared `memory.high` fixture at 22 MiB. Bypass
uses no owner slot. Keep reserves a slot and retains payload. Shed
primes with the same reservation as keep, drops only the derived
payload cache, and pauses payload fills before the three repeat batches.
No arm forces Linux to drop file pages during timing. Each run rotates
arm order across four matched rounds; the repeat reverses that order.

The QA-only control uses the existing live owner identity checks and
refuses the wrong Pool UUID. It releases payload and table charge,
revokes outstanding fill tickets, and keeps the reservation, the import
ID, and the separately charged buffered manifest. The test only uses a
fixed read-only root. It does not exercise dirty data or concurrent
fill completion. A separate resume check drops one file's Linux pages,
then observes an exact cold refill and an exact owner-cache hit.

The table shows medians as first run / repeat. The final column adds
priming, all three repeat batches, and the pause request where used.
The pause timer includes the status lookup and socket round trip. The
batch timers include byte checks but not the separate EOF checks.

| Arm | First repeat (ms) | All repeat batches (ms per batch) | Repeat `pread` p95 (ms) | Measured work including pause (ms) |
| --- | ---: | ---: | ---: | ---: |
| Bypass | 34.58 / 30.95 | 31.63 / 29.50 | 0.168 / 0.156 | 196.33 / 193.40 |
| Keep | 49.84 / 47.40 | 50.47 / 46.36 | 0.368 / 0.346 | 262.28 / 257.62 |
| Shed | 82.78 / 78.23 | 37.35 / 35.28 | 0.207 / 0.188 | 355.05 / 372.31 |

Shed released 8,400,144 bytes of owner charge each time. The cgroup's
anonymous charge fell by 7,820–8,076 KiB across the sampled transition.
The request took 97–103 ms. The first repeat still faulted pages,
but all 2,048 Linux file pages were resident before the second and
third repeat in every shed arm. Linux recorded no `memory.high` events
during the shed or bypass repeats, versus 682 across the keep repeats.
The reserved slot remained held after shedding. Guest CPU steal across
timed batches was 0% and 0.12%.

All 12,288 priming and repeat reads returned exact bytes, and the eight
resume checks verified a refill and a hit. Fresh imports checked 256
files and the exported images stayed unchanged. Shedding relieved
pressure but did not pay for this short workload. Keep current
admission. The trial does not qualify an automatic trigger, early
shedding, a longer workload, writers, or parity with OpenZFS or CephFS.

| Evidence | SHA-256 |
| --- | --- |
| QA CLI (diagnostic revision `08c47789`, not merged) | `718a8f435497bd1f0be2daad43d7cc269962b37bee3d8306799fd67602176f98` |
| First run | `2cb1a7a33bb7ec21ebbcbfa2412a938b817ba32041729389be7bdbb10e56c690` |
| Repeat run | `d36938684a45891ce4c087363d07fc253d316aca99502019fabb9909a058fe5e` |

### Compare early owner payload admission

On Linux `7.0.0-44-generic`, use one diagnostic build and the same
exported 128-file member for all arms within a run. Read each 64 KiB
file once to prime, then repeat three times on the same descriptors.
The shared arms put the owner and reader under `memory.high` at 22 MiB
with no explicit page discard. The independent arms keep the owner
outside the reader's cgroup and use `memory.reclaim` before each repeat.
`mincore` verifies that all reader file pages are absent before those
repeats. `memory.max` stays unlimited in both setups.

Compare bypass with three ways to use a reserved slot: keep on the
first completed whole-file read; wait for a second completed owner
read of that file; or retain at most 2 MiB of payload and tables using
the existing eviction policy. The second-completion trial keeps bounded
inode history, not file data, until a second complete reply. It does not
use a cgroup pressure signal. The cap comes from the earlier fixture's
measured headroom, not from an automatic sizing rule.

Each run rotates the arm order across four matched rounds; the second
run reverses the order. The table gives median batch time summed over
priming and all three repeats, in milliseconds. Batch time includes
byte checks but excludes explicit reclaim requests, separate EOF
checks, and import and export.

| Admission | Shared, first / repeat | Independent, first / repeat |
| --- | ---: | ---: |
| Bypass | 195 / 186 | 417 / 382 |
| First completion | 300 / 273 | 268 / 264 |
| Second completion | 204 / 213 | 323 / 321 |
| 2 MiB cap | 209 / 222 | 448 / 415 |

With shared pressure, bypass, second completion, and the cap kept all
2,048 Linux file pages resident before every repeat. None registered a
`memory.high` event in the repeat batches. First-fill retention recorded
679 high events in those batches. Second completion beat first-fill
retention in all eight matched shared rounds; it took longer than
bypass in six. Neither delayed nor capped admission needed an owner
hit when Linux could serve the resident pages.

With reader-only reclaim, second completion beat bypass in all eight
rounds. It read from the backing path once more before filling, then
served all 2,048 reads in the final two repeat batches across the eight
rounds. First-fill retention served all three repeats from the owner
cache and had the lower paired median total in both runs. The cap had
zero hits and evicted 3,072 entries during the independent repeats.
The explicit reclaim was outside the read timer; median requests took
13–18 ms across the arms.

All 32,768 priming and repeat reads returned exact bytes. Fresh
read-only imports checked 256 files, and both exported members stayed
unchanged. Aggregate guest CPU steal during the measured batches was
0.13% and 0.11%. This compares the two ways clean file pages can come
under reclaim for one read-only working set. It does not cover mixed
hot and scan demand, writers, or parity with OpenZFS or CephFS. Keep
the existing admission default.

| Evidence | SHA-256 |
| --- | --- |
| QA CLI (diagnostic revision `62fdee38`, not merged) | `49af857fc202bd81b4fcf102052af89d337849ebf615063528b3485adad549b0` |
| First run | `ced9db18ff95b4d4b01b5c64dffd0762bdcbd945b19cf33366cf7114cacaad69` |
| Repeat run | `aa0ac458f022314ad33be7e1ff14afac6736b93f263485d9c9dd59857370869d` |

### Mix hot files with a returning scan

Use the diagnostic build from the early admission trial on Linux
`7.0.0-44-generic`. Compare bypass, first completion, and second completion
on a fixed read-only FUSE mount. The owner and reader share the same
22 MiB `memory.high` threshold. Each arm uses the same exported image
within the run and keeps its 128 file descriptors open across all phases.

Read 32 hot files of 64 KiB each, discard their Linux pages, and read
them again to establish owner demand. Interleave those files with
96 first-touch scan files, then repeat the same interleaving three
times. In the natural arm, leave Linux residency alone for those
repeats. In the scan-discard arm, ask Linux to drop only the scan files'
pages before each repeat, and verify zero resident scan pages with
`mincore`. Finish by discarding only the hot files' Linux pages and
reading them again. This tests hot-set retention separately from Linux
serving resident pages. The explicit discards control residency; they
do not simulate host-wide reclaim.

Each run rotates admission order across four matched rounds; the second
run reverses the order. The table shows first run / repeat. Whole-run
time sums the seven read batches, including priming and the final hot
check. It includes byte checks but excludes requests to discard pages,
EOF checks, and import and export. The p95 columns give the median batch
p95 for each read class over the three interleaved repeat batches.

| Scan repeats | Admission | Whole-run time (ms) | Hot read p95 (ms) | Scan read p95 (ms) |
| --- | --- | ---: | ---: | ---: |
| Natural | Bypass | 400 / 251 | 0.247 / 0.181 | 0.250 / 0.180 |
| Natural | First completion | 591 / 330 | 0.595 / 0.406 | 0.920 / 0.436 |
| Natural | Second completion | 397 / 287 | 0.264 / 0.200 | 0.258 / 0.197 |
| Scan pages discarded | Bypass | 527 / 424 | 0.324 / 0.221 | 1.129 / 0.831 |
| Scan pages discarded | First completion | 538 / 394 | 0.699 / 0.425 | 0.993 / 0.485 |
| Scan pages discarded | Second completion | 547 / 448 | 0.565 / 0.514 | 0.934 / 0.582 |

Second completion admitted none of the first-touch scan. In the
natural repeats it retained only the 32 hot files, charged 2,100,048
bytes for payload and tables, and recorded no `memory.high` events.
It beat first completion on whole-run time in all eight natural
rounds, but did not beat bypass in both runs. First completion admitted
all scan files at first touch and recorded 634 high events during the
natural repeats across the two runs.

After the first scan discard, second completion admitted all 96 scan
files in the next pass and grew to 8,400,144 bytes of payload and table
charge. It recorded 486 high events over the three discard repeats and
did not establish a timing gain over first completion or bypass. Neither
retention arm evicted a file from the owner cache. Each retention
policy served all 512 of its final hot reads from the owner cache after
the hot-only page discard. The rule delayed shared reclaim until the
scan returned; it did not prevent that reclaim.

All 29,184 timed reads returned exact bytes. Fresh read-only imports
checked 256 files, and both exported members stayed unchanged.
Aggregate guest CPU steal during measured batches was 2.06% and 0.40%.
Keep the existing admission defaults. This fixture uses adjacent inode
groups, a working set within the owner limit, and no competing writer.
It does not qualify inode-history collision handling, cache pressure
from other Pools, or parity with OpenZFS or CephFS.

| Evidence | SHA-256 |
| --- | --- |
| QA CLI (diagnostic revision `62fdee38`, not merged) | `49af857fc202bd81b4fcf102052af89d337849ebf615063528b3485adad549b0` |
| First run | `b9eef1eccfaeec2e4444b411cb4178abba5ac9eb1892504f67f3eba8bc97c824` |
| Repeat run | `8f46b31da7a5d604ef2d1f37b89dc96a0d778f1001faf5dc312dd592c7490d83` |

### Count intervening files at the owner

Trace the same mixed fixed read-only FUSE workload under the 22 MiB
shared threshold. Use the same second-completion diagnostic binary.
Compare natural repeat reads, the same scan order after verified
scan-only page discard, and a scan that reverses direction after each
discard. Keep the hot-file order unchanged. Run four rounds per case
and repeat with the case order reversed.

Match each `FUSE_READ` send and reply to a synchronous application
read. Check that the trace lost no events and that per-batch request
counts agree with the owner's hit and miss deltas. Count distinct
files between successive full 64 KiB owner replies for the same file.
Exclude Linux page hits and partial replies from this distance. This
measures the request stream under the tested policy; changing that
policy can change the stream. Do not treat the counts as a replay of
a new policy or the traced runs as a timing comparison.

| Return | Intervening files at the owner | Returns at distance 31 or less |
| --- | ---: | ---: |
| Hot priming, all three cases | 31 | 768 / 768 |
| First scan repeat, natural | 73–87 | 0 / 216 |
| First scan repeat, same order after discard | 95–115 | 0 / 768 |
| First scan repeat, reversed after discard | 0–115 | 219 / 768 |

A cutoff of 31 would keep all the hot priming returns and reject the
same-order repeat in this sample. The reversed scan put six returns
at exactly 31 and 213 below it. Lowering the cutoff would reject all
hot priming returns without excluding the shortest scan returns. The
first natural repeat did not reach the owner for any scan file in
five arms. In the other three, it reached the owner for 63, 72, and
81 scan files, despite the prior residency sample finding all scan
pages present. Use actual requests, not the residency sample alone,
to count reuse.

All 14,592 application reads returned exact bytes. They produced
11,161 traced owner requests, including 43 partial replies. Fresh
read-only imports checked 256 files, and both exported members
stayed unchanged. This rejects a fixed revisit-distance cutoff as the
sole rule for this workload; it does not measure a combined admission
policy or qualify any runtime change.

| Evidence | SHA-256 |
| --- | --- |
| QA CLI (diagnostic revision `62fdee38`, not merged) | `49af857fc202bd81b4fcf102052af89d337849ebf615063528b3485adad549b0` |
| First trace run | `d941ab444a5750eac5d7edf87559f02b1b95bf9c1bd743c696c04960d59fb63a` |
| Repeat trace run | `f455b496ce2b665cea359c629d1e88bcd9e5f9db3b8eafe5c142442c1140c9a4` |

## Share one page between repeated interior windows

Run `shared-window-page.py STOCK CANDIDATE SCRATCH` in the same private
Linux runtime as the other mounted fixtures. Use release builds that
differ only in shared-page admission and both expose `miss_requested_bytes`.
Pass `--reverse` to reverse the case and within-case build order. The
fixture uses a RAM-backed member and runs untimed.

Fill the mounted dataset with 128 complete files. Read one 8 KiB window
twice and then another 8 KiB window one page away twice. Discard client
pages before every checked read. Alternate the two windows for 12 more
reads and sample the live Pool cache counters.

| Case | Dataset room after the first window | Owner misses in 12 rereads, stock → shared | Requested miss bytes, stock → shared |
| --- | ---: | ---: | ---: |
| Higher or lower adjacent window | 7,920 B | 9 → 0 | 73,728 → 0 |
| Higher adjacent window, tight control | 3,824 B | 9 → 9 | 73,728 → 73,728 |

The shared-page trial held 12,288 B instead of 8,192 B for the inode.
All 128 existing whole-file copies hit on return in this test.
The 12 one-pass scan reads still installed no windows. The overwrite
invalidated the resident window; reads after overwrite and truncate,
including the short read at EOF, returned exact bytes. The two orders
agreed across 12 mounts and 3,432 checked reads. Fresh read-only imports
checked another 1,572 files. The counters measure owner cache activity,
not disk traffic or a latency lead over another filesystem.

### Replay a formerly hot set once

At a 16 MiB dataset limit, read disjoint sets A and B until each has
been fully hot, then make A hot again. Replay B once, in reverse order
or a fresh shuffle. In one arm, resume A for two passes. In the other,
repeat B for two passes. Keep the requests and their order identical
through the end of B's first replay. The 63-file sets fit together;
the 127-file sets do not. Each file is 128 KiB.

Run as root in a disposable Linux guest with a private `/run` and
the mount and network namespaces unshared:

```sh
unshare --mount --propagation private --net bash -ec '
    umask 022
    mount -t tmpfs -o mode=0755,size=16m tmpfs /run
    mkdir /run/tidefs
    exec python3 -B validation/mounted-ram-admission/known-set-replay.py "$@"
' sh TIDEFSCTL SCRATCH --backing ext4-cold
```

Use `--backing ext4-warm` on an ext4 scratch directory or
`--backing tmpfs` on tmpfs. With `--reverse`, the test reverses the
order of the sizes and swaps which continuation runs first for each
read order. It drops Linux client pages before reads, then checks the
bytes returned and samples the live Pool cache. In the ext4 arms, it
checks residency of the private member file before the replay and each
continuation pass. It does not drop the guest's other caches.

On December 19, 2026, we ran both orders on `tidefs/tidefs@9ad6aa0168`
with the live miss-byte counter from `tidefs/tidefs@c9b6aa3be8`.
Across the three backing modes, 48 mounted arms checked 63,840 reads
and 2,280 files after read-only reimport. The owner counters and
residency matched for the shared prefix in each pair.

| Files per set | After first replay of B | Misses on first replay | Misses on next two passes | Evictions on next two passes |
| ---: | --- | ---: | ---: | ---: |
| 63 | Resume A or repeat B | 0 | 0, 0 | 0, 0 |
| 127 | Resume A | 127 | 0, 0 | 0, 0 |
| 127 | Repeat B | 127 | 127, 0 | 127, 0 |

At 127 files per set, the owner bypassed all 127 fills on the first
replay, so A stayed resident. With cold ext4 backing, each first
replay transferred 16.57–19.65 MiB from the guest partition.
Repeating B transferred another 16.57–19.59 MiB on the next pass.
Returning to A cost at most 1.07 MiB on either pass despite recording
zero payload misses. Owner `read_bytes` confirmed that difference;
the test does not attribute the remaining reads to a specific owner
operation. With the member warm, both counters stayed at zero. These
are guest transfers, not physical-device reads or latency results.

| Evidence | Forward SHA-256 | Reverse SHA-256 |
| --- | --- | --- |
| tmpfs | `4b8c5db9b06f83bb994788c128fb8402d7d8901e03a10c2bbd9bb08ffcc4b013` | `59e2dbc623f69c627c3823f51faf1d81bbc12323864565c115ddc796e4664f9d` |
| Warm ext4 | `e58c2d4ce17393d3143b2c3065eafef054c384e9e6fb13edd8b614645df964fc` | `7bf4f64bc90267843d6fbe8d3e8f4d26b7285f35fb0588d0fb140b5795a45050` |
| Cold ext4 | `824404f65aece2f7147ab3250016e921cd8678917aec79f44c6bd327bdeb051c` | `b3a3b2d3c0a1ad5f6b7e8602f17ffd5c38a0d96c03fd3d09c853a681da2bb51f` |

#### Identify the member reads

For a separate diagnostic run, add `--trace-dir TRACE_DIR` to the
command above. Use an empty, private tmpfs directory for `TRACE_DIR`
and a release binary with symbols. The fixture attaches `strace` to
the mounted owner only for the replay and its two continuations. It
filters for the private member file, omits buffer contents, and writes
calls and stacks to a file per thread. The JSON reports the trace file
prefix and the realtime bounds of each read pass. Classify successful
reads by the calling stack, keeping background reclaim separate from
foreground file reads. The returned bytes in a syscall are not device
transfers. Tracing changes when reclaim can run, so use the untraced
arms for transfer totals and do not compare traced timings.

On the same release build, both cold ext4 orders matched the untraced
cache counters and residency in all 16 mounted arms. We checked 21,280
mounted reads and 760 files after read-only reimport. Of the 48 traced
passes, 36 had no payload misses and no foreground member reads. Only
seven of those passes read the member at all: their stacks led to the
background reclaim queue, and each also recorded guest partition reads.
On each of the 12 miss passes, the foreground path issued 762 member
reads for 127 files: five small reads and one `preadv` for the file-body
frame per file. Those calls returned 16,970,756 bytes in each miss pass,
of which 16,680,180 bytes came from the file-body reads. This measures
call counts and returned bytes, not each call's latency.

| Trace evidence | Forward SHA-256 | Reverse SHA-256 |
| --- | --- | --- |
| JSONL | `85cdab2700c66818a8d67c7a511229c00de02c28cf40db42fd7b7bb4bc4a467b` | `460734e210a2d4e92533e51319dd1eb2ee6e8283c55a3f00120938777e5be909` |
| Per-thread trace archive | `555d86a42d6e1e5447a7491db8ca696888088625f3b558c806b02b3433ed2900` | `decdebfe116d2d6212438c10a565af3c3e89711645e24e8de2ace1b99e70a082` |

#### Count discarded table allocations on scan bypass

Keep the existing refill order for the formerly hot replay. On Linux
`7.0.0-44-generic`, a diagnostic build of `tidefs/tidefs@c9b6aa3be8`
logged the sizes of newly allocated entry and eviction-order tables
at the `try_insert` scan-bypass return. It recorded zero allocations
across 3,048 bypasses. The existing entry and order tables had enough
capacity at the observed 127-file occupancy. Moving the bypass earlier
would not remove a table allocation in this workload.

The diagnostic and stock builds ran `known-set-replay.py` on tmpfs in
both build orders and with both fixture orders. Across 16 matched pairs,
the cache counters and residency matched on each pass. All 42,560
mounted reads and 1,520 file checks after read-only reimport matched
their expected bytes. The diagnostic did not change admission or
storage checks and was not a latency test. This result does not cover
refills at other occupancies or after unrelated table churn.

#### Time cache hits after a durable unlink

Run the timing control on an exclusive Linux QA guest from the repo root.
Use a private scratch directory on guest ext4 or under `/dev/shm` for
tmpfs. Repeat with `--reverse` to swap which arm starts each pair.

```bash
sudo unshare --mount --propagation private --net -- bash -ec '
  umask 022; mount -t tmpfs -o mode=0755,size=16m tmpfs /run
  mkdir /run/tidefs
  exec python3 validation/mounted-ram-admission/reclaim-hit-timing.py "$@"
' bash /absolute/path/to/tidefsctl /absolute/path/to/scratch --pairs 4
```

Both arms prime the same 32 files of 128 KiB and keep them open. The
reclaim arm unlinks a separate 1 MiB file and syncs its directory before
the first timed offer. The control does this after its 400 reads. Both
use the normal writable owner and wait for it to retire a marked chunk
before export. The fixture looks for the chunk's deletion record on the
disposable member outside the timed interval. It does not timestamp
reclaim slices, or prove that reclaim overlapped any particular read.

The fixture offers 100 reads per second, requests kernel page discard
before each `pread`, and records both issue and completion relative to
the offer. It checks every returned byte. Recorded completion includes
late issue and queueing; it excludes the byte check for that read.
Neither arm uses syscall tracing or cache polling during the timed reads.
`O_DIRECT` bypassed owner payload retention on this build, so it was
not used for the timing comparison.

On Linux `7.0.0-44-generic` the frozen `tidefs/tidefs@c9b6aa3be8` release runtime
completed 16 matched pairs. All 32 arms had 400 hits and 52,428,800 hit
bytes, no new misses or fills, and the same 4,197,200-byte cache charge.
The deletion record was present after the wave in all 16 reclaim arms
and absent in all 16 controls until those arms also unlinked. All 12,800
timed reads and 1,024 file reads after read-only reimport matched their
expected bytes.

| Backing | Starting order | Median completion p95 (ms), control → reclaim | Guest steal range across arms |
| --- | --- | ---: | ---: |
| tmpfs | Control first | 81.79 → 3.52 | 1.49–10.58% |
| tmpfs | Reclaim first | 5.76 → 14.69 | 1.27–15.40% |
| ext4 | Control first | 2.54 → 2.37 | 0.36–17.48% |
| ext4 | Reclaim first | 2.45 → 2.84 | 0.22–7.81% |

The owner accounted no storage reads in either arm. It reported extra
bytes returned by read syscalls in all reclaim arms and extra storage
writes on ext4. The completion p95 changed direction when the starting
order reversed, and guest CPU steal varied across arms. This verifies
cache residency and reclaim progress, not the latency cost of reclaim.
Leave scheduling unchanged. Before testing a priority change, bound
steal and measure completion near actual reclaim progress as well as
the time to retire the debt. Do not trade reclaim progress for a lower
read p95.

##### Match reads to reclaim slices

On a disposable QA guest with tracefs mounted, use a symbol-bearing
release build and add `--trace-dir /absolute/path/to/empty-directory`.
Run the same workload without this option to check for tracing effects.
Use the same CPU set for the reader and owner, for example by running
the command above under `taskset -c 0-2`. Use `--max-steal-percent 2`
to flag any allowed CPU that exceeds 2% steal in the one-second
preflight or the read wave. Use only pairs where both arms pass this
budget to compare latency. The script retains measurements from failed
arms so you can see why they failed.

The fixture places Linux userspace probes at entry to and return from
the mounted owner's reclaim tick. It captures those timestamps in the
same monotonic clock as the reader. Compare the `pread` issue and return
interval with the completed `slices_ns` intervals; an unfinished slice
is listed separately. Overlap means the two operations were in flight
at the same time. It does not show that the reader waited for reclaim.
The last slice in the trace does not timestamp retirement. The fixture
checks the member after the wave and records the first confirmation of
the deletion record (`first_confirmed_retirement_ns`).

On the same frozen build, 16 ext4 pairs (eight traced, eight untraced)
again returned 12,800 exact bytes-checked reads and verified 1,024
files after read-only reimport. Cache hits, bytes, and residency matched
across arms. In the traced waves, 120 reads overlapped completed slices
after the pre-wave operation in the unlink arms, versus 88 in the
controls. The controls did not unlink until after their reads, so
reclaim ticks alone cannot identify work for the marked chunk. The
deletion record still separated the arms. None of the eight traced
pairs passed the steal budget in both arms. One of eight untraced pairs
passed, which is not enough to compare the tail or judge tracing cost.
Leave scheduling unchanged.

### Measure the shared page's competition for headroom

Add `--cases higher compete --backing ext4-cold` to the same command.
Use the pre-change build and the shared-page build from `0052f31900`.
Repeat with `--backing ext4-warm` and reverse both orders with
`--reverse`. Use a scratch directory on guest ext4. Before each
measured batch, the fixture verifies zero resident backing-file
pages in cold mode or all 65,536 pages in warm mode. It touches only
its own member file. It records guest partition and owner I/O
counters outside the cache-status calls.

In `compete`, read a new 4 KiB file after the overlap rereads and
the first return of the 128 resident whole files. Then read that
same set in insertion order, followed by the newcomer and the two
overlapping windows. Repeat without resetting the owner.

| Phase in the competing case | Owner misses, stock → shared | Bytes evicted, stock → shared |
| --- | ---: | ---: |
| 12 overlapping rereads | 9 → 0 | 0 → 0 |
| Arrival of the 4 KiB file | 1 → 1 | 0 → 131,072 |
| Return pass 1 | 2 → 129 | 0 → 16,752,640 |
| Return pass 2 | 1 → 129 | 0 → 16,752,640 |

In both cold build orders, the shared page saved 136 KiB of guest
partition reads in the competing case before the arrival. Over the two
return passes, guest partition reads rose from 2.20–2.24 MiB to
37.31–39.51 MiB. Warm backing hid those extra storage reads but left
the owner misses intact.
The partition counter includes other guest I/O; the owner's own storage
counter showed the same direction. Neither measures physical media reads.

TideFS restores the pre-change read cache. The overlap refill left the
other resident files alone; the next complete-file admission started
the eviction chain.

## Check the cost of a full fill-ticket table

The trial stores 16 inode numbers and two bitmaps. The occupied bitmap
selects the same first free slot as the array. The live bitmap limits
an inode fence to tickets that can still publish. Revocation does not
free the slot; only the ticket's completion does. On x86-64, the slot
storage shrank from 256 to 136 bytes per mount.

An isolated Rust loop measured the cost of trying to revoke an inode
absent from the table at fixed occupancy. Each build ran eight batches
per occupancy with alternating starts on one guest vCPU. These medians
are thread CPU nanoseconds per loop iteration, not mounted I/O timings.

| Live tickets | Stock | Trial |
|---:|---:|---:|
| 0 | 34.51 | 7.57 |
| 1 | 32.39 | 11.07 |
| 4 | 37.23 | 18.36 |
| 8 | 47.88 | 31.22 |
| 16 | 52.09 | 58.82 |

Wall-clock medians moved in the same directions, with larger variation.
The paired FUSE checks matched cache counters and residency other than
elapsed-time counters, in both build orders. They covered 680 exact
mounted reads, four EOF checks, and 12 files after read-only reimport.
The separate read-after-write fixture also checked 8,192 batch reads;
Linux served different numbers from its page cache in the two runs.
Neither mounted fixture measures ticket exhaustion under a concurrent
read load. TideFS keeps the array rather than trading a small storage
saving for slower checks in the isolated full-table case.

## Distinguish invalidation from eviction

Run `invalidated-bytes.py BASELINE CANDIDATE SCRATCH` in the same private
Linux FUSE runtime. Use a baseline without the counter and a release
build with it. Repeat with `--candidate-first` to reverse the build
order. The runner seeds separate disposable Pools for each build.

The matched runs checked 680 mounted reads, four EOF reads, and 12 files
after read-only reimport. A child truncate invalidated 8,192 bytes once.
Detaching that child moved the contribution to `retired_activity` without
raising the Pool total. Root rollback dropped a 128 KiB complete entry and
69,640 bytes from a packed header and body (including the eight-byte bitmap),
for a cumulative Pool total of 208,904 bytes. A seven-byte refresh added
nothing. In the independent Pool, a pressured refill evicted 131,072 bytes
without raising `invalidated_bytes`. A fresh import reset both activity scopes.

The runner checks live text, full JSON, cache-only JSON and activity-only
JSON. The builds matched for sampled residency and existing activity
counters other than elapsed-time counters. This is a byte-accounting and
readback check, not a latency or device-I/O comparison.

## Verify shared admission with a managed block reader

Use the [clustered ublk runner](../clustered-ublk-cut/README.md) with an
installed CLI package, an RXE guest image kit, a kernel with built-in FUSE,
and `fusermount3` on the test host. Use separate output directories and add
the following options to the RXE invocation, replacing `fuse-first` with
`fuse-second` in the second run:

```text
--blocks 3 --member-mib 192 --warm-minority-read --reader-cache-frames 2 --reader-host-ram fuse-first
```

The FUSE owner and read-only ublk attachment share one guest and one slot.
The runner checks exact bytes on both carriers, counts RXE payload traffic
and verifies voter responses. It then verifies clean grant returns and a
FUSE reopen with retention. The mixed modes stop before the minority cut;
`--reader-host-ram free` and `full` still run that cut. The mixed modes do
not measure latency or demonstrate a distributed memory limit.

Replace `fuse-first` with `fuse-reader-loss` to test process loss. The
managed reader serves an exact warm read, and the ordinary FUSE mount
serves exact data without retention while the reader holds the only slot.
The runner kills the reader with `SIGKILL` and verifies that it left no
return checkpoint. The existing FUSE mount stays uncached; a fresh import
takes the released slot and retains 64 KiB of exact file data. After the
frame source returns, quorum still reports the exact lost reader grant
and refuses a distinct writer. This checks node-local RAM reuse, not
reclamation of the lost grant or a cluster-wide budget.
