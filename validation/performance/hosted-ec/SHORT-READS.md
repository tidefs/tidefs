# Short file reads on the host read lane

The private hosted path refused both a request below 4 KiB and a larger
request that clipped below 4 KiB at EOF. The candidate admits any nonempty
range within the existing request limit. Chunk count, raw byte credits,
receipt matching, checksum verification, and live inode revalidation are
unchanged. The [Rocq model](../../../proofs/local-root/HostedShortRead.v)
checks the range arithmetic. Empty reads still issue no hosted request.

## Disposable Linux FUSE checks

The baseline returned exact data without using the provider for a buffered
4 KiB request clipped to a 1 KiB tail on both raw singleton and healthy
2+1 media. It also bypassed the provider for an aligned 512-byte `O_DIRECT`
request on 2+1. The candidate posted those same reads to the shared host
provider. While the provider held one real member payload read, another
file on the same mount and a file on a different Pool process completed
through that provider. Both Pools reopened byte-exact. An injected error
in the second EC data shard returned `EIO` without delivering bytes;
the clean retry and both reopens matched. The ordinary 4 KiB EC and FIFO
saturation regressions also passed.

| Check | Result record SHA-256 |
| --- | --- |
| Baseline 2+1 EOF tail | `35886e17a53103e3773e90fdb7a73acad8bb7a984b58885b2c7813645e5971fe` |
| Baseline singleton EOF tail | `db0a606bb94079c902ead15e041fe6f0fe4322fe3e34ce10fad5d20f4d44a977` |
| Candidate 2+1 EOF tail | `639ea6dd0aba61d5f5b1b60b7c8b9761818a3b0a77070976763297df5d3b9b9f` |
| Candidate singleton EOF tail | `8ac285618ee09abc4e4b5f547febb5089574eb064a47c1c548c1f9344236f6a9` |
| Candidate second-shard corruption | `763c938569f0ce9fe5ffeb97a530116f94f9af51c8f72baa399637096e56ddad` |
| Baseline 512-byte direct read | `c6fc1eb42203f75da90ee5cca0ef6ced71e12e899d3e77f0b55b646ab12e0f2a` |
| Candidate 512-byte direct read | `b226af1b2bb8cbc7cbffd69c93e3da87f69a26da908738314e4449d9fa7a85c4` |

Baseline `9666d8fc9`; candidate `72360211d`; fixture `4452f51e2`.
Candidate CLI SHA-256:
`079e136414ecb5c8ad4ceefef6e0142f8efda446199d0125c99af6e88c6f8933`.

The runtime remains private. The checks cover clean plain chunks on
read-only imports, not dirty or transformed chunks, kernel writeback-cache,
or all normal FUSE reads. This is a dispatch and progress check, not an
OpenZFS throughput comparison.

The [read framing follow-up](READ-FRAMING.md) tests moving one media read
out of the admission step.
