# Per-chunk socket handoff loses to local encoding

Keep this private prototype off `master`. Two different Linux FUSE Pool
owners used the same codec service. The handoff increased close latency
and did not improve throughput. It ran on the existing detached `FLUSH`
path, after the write had entered the Pool. It did not receive another
same-mount request while a checkpoint was held.

## What the worker owned

The owner retained the exact dirty bytes and policy while a fixed-width
service chose whether to compress one chunk. One Unix stream connection
carried each chunk, with no Pool, inode, or member descriptor. A plain
reply named the retained input without returning another plaintext copy.
For compressed output, the owner checked the algorithm and length, decoded
to the bounded input length, and compared the exact bytes. It bound the
frame in the Pool process. The existing live-image check and ordinary
publisher still decided whether to seal it. Losing a reply or failing its
checks returned the untouched input to the local encoder.

With one host worker occupied by an idle connection, the peer Pool's close
waited. With two workers, the peer closed and synchronized while the first
slot stayed occupied. That establishes shared service capacity against an
explicit hold, not fair admission or same-mount progress. In a separate
run, both distinct owner processes waited at the socket before the fixture
killed the service. Both operations finished via local encoding. Killing
each owner after its sync and reopening read-only recovered exact bytes.

The fixture also had the real encoder compress a different input of the
same length and return it through a proxy. All eight replies used the
expected codec and had a valid compressed length. The cold reopens still
returned the original files from both Pools. The reply check prevented
binding the worker's substituted bytes.

## Matched timings

Two independent mounted Pools each wrote and closed a new 256 KiB file,
then reopened it for `fsync`. Zstd encoded three chunks and left one plain.
There were 80 files per run and three interleaved runs per mode. Each cell
is the median of three run statistics. Throughput includes synchronization.
Close latency includes the write but excludes the subsequent sync. Setup,
the width probes, process cuts, and cold verification are outside timing.

| Mode | MiB/s | Close p50 (ms) | Close p95 (ms) | Durable p95 (ms) |
| --- | ---: | ---: | ---: | ---: |
| Stock TideFS | 35.697 | 5.181 | 6.771 | 14.684 |
| Candidate, same binary with no socket | 37.417 | 5.047 | 6.692 | 14.956 |
| Candidate, one host worker | 34.004 | 6.047 | 7.382 | 15.565 |
| Candidate, two host workers | 35.151 | 5.853 | 7.077 | 15.442 |

Against the same binary without handoff, two workers lost 6.1% throughput
and added 16% to close p50. Each two-worker run was slower than each local
run in throughput and close p50. These timings include the socket copies,
setup, waiting, and exact-result decoding together. They do not measure
those costs separately and are not an OpenZFS comparison. Worker width
alone did not save this path. Route a bounded foreground job at the request
boundary before trying another codec transport. Do not remove the owner
comparison while relying on the same reply contract.

## Inputs

| Input | Revision or SHA-256 |
| --- | --- |
| Stock runtime | `71a379f50077d3196bbc0c2a84661dcf8638557e` |
| Candidate runtime | `d00fae0a86f4398ea91612d197bb6cdeee05ae97` |
| Private trial and fixture, branch `experiment/host-chunk-codec` | `46a62ed107ddce572380a0dcd286bbab38af5fc1` |
| Stock CLI | `0b8a5342b470cacff4c8edbb715bf6cd17cc19cd8dad46189efab77a80fe385d` |
| Candidate CLI | `dad3ccb363604407c34d785105133a227dd8ba65de4683693596c8e347979cf6` |
| Codec provider | `1eff2fba56b313d221c0c93f070e10bd45b95659e823e742c176c983bd37a3b9` |
| Interleaved 80-file runs, original fixture before wrong-reply case | `c2c4612b5954086963f39ee97faa10f17380d60a305865ea5dbdcf8de4eba46b` |
| Wrong-reply and worker-loss run | `c89d4879c531c98aea39d37a4ae17f1022b33a607df05224deda69759b53d636` |
| Linux | `7.0.0-44-generic` |
