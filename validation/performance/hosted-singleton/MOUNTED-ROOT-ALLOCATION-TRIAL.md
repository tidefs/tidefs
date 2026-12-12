# Mounted detached file allocation trial

This experimental format is for fresh, disposable regular-file media only.
On an isolated Linux test host with `/dev/fuse`, build from this branch:

```sh
cargo build --locked --release -p tidefsctl --features root-bound-allocation-trial
```

Run `mounted-detached-file-allocation.py` with the resulting binary and an
empty scratch directory. Run it as root inside a private mount namespace,
with an empty tmpfs at `/run/tidefs` and scratch-local `HOME`,
`XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and `XDG_CACHE_HOME`. The runner creates
its own member file and unique Pool name. Do not run it against live Pools.

The Linux run at `dcb04ebc9` wrote an ordinary 128 KiB FUSE file and synced
it. A snapshot kept offset 129622016 at birth 7 through export and remount,
and a sibling was allocated at 129757184. After the snapshot was destroyed,
a new write reused 129622016 at birth 4114. Both files returned exact bytes
after the final clean remount. The filesystem-engine test also checked
that each `sync_inode` advanced the canonical Pool generation once.

## Process cuts during mounted snapshot deletion

To run the recovery cases, build the existing selector fault interposer from
this checkout and pass its absolute path to the runner:

```sh
cc -O2 -shared -fPIC validation/selector-activation/fault.c -o /absolute/qa/cuts.so -ldl
python3 validation/performance/hosted-singleton/mounted-detached-file-allocation.py \
  /absolute/qa/tidefsctl /absolute/qa/scratch --cut cut-first --shim /absolute/qa/cuts.so
```

Repeat with `--cut cut-second`. Run both in the isolated environment above.
The interposer stops the foreground owner immediately before the specified
selector write for this member. The interrupted destroy never reports success.
Read-only FUSE import checks which view survived. A fresh writable import then
writes and syncs a file, and the runner checks the actual member offset and birth.

| Cut | Owner exit | Recovered snapshot | Offset and birth of next write |
| --- | ---: | --- | --- |
| Before first selector copy | 192 | Present; extracted bytes match | 129892352 at 8209; original 129622016 at 7 remains intact |
| Before second selector copy | 193 | Absent | Original offset 129622016 at new birth 8211 |

Both recovered the unrelated sibling unchanged. Each run checked both current
files after another clean remount. These are Linux process cuts on file-backed
media, not power-loss tests. Independent reader lifetime, host-wide capacity,
and matched performance remain unverified.

| Artifact | Revision or SHA-256 |
| --- | --- |
| Tested implementation | `dcb04ebc9f5ed289d72190c48ff10637d3a84844` |
| Linux CLI | `1ca31608a23f6421d0c4194b849a0b0cbda8b73d9bd70a7881a680130890362c` |
| Selector interposer | `4550e765abc202a2c51ecbf0f1762a465939498de0629397d04b6ab7c754009f` |
| Cut runner | `975ca1d0c15f2b52289ebef41677e4ef596c282c533cf570019485844f3b5123` |


## Mounted scrub detects damaged bodies

Run the same fixture with `--scrub`. The runner flips one byte in the selected
body on its disposable test image, then puts the byte back. No repair is
requested or attempted.

- `snapshot scrub` passed on the retained birth, reported the checksum error
  after the byte changed, and passed again after restoration.
- `pool scrub` checked four blocks after reusing the slot. It reported one
  unreadable content chunk when that new birth was damaged. The sibling file
  returned its exact bytes. All four blocks passed after fixture restoration.

The live scrub diagnostic correctly reports the checksum error, but its
placement field still says `receipt-missing` for a detached birth. That label
should distinguish a damaged body from a missing allocation reference.

| Artifact | SHA-256 |
| --- | --- |
| Scrub runner | `f2d1b4cf9fa096b49c09662142c50c109b4e17a6b1ae4f481e8da838b292b48d` |
| Linux scrub run | `7a2bd73c09cc8c5c4d59652c6c3a655555f87d75f44f9b3ac00dd1610c56b8d5` |
