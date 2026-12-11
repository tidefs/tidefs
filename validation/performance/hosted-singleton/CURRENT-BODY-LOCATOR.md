# Resolve a detached body through its current Pool receipt

A private Linux raw-singleton test served a detached body through both
ordinary and strict Pool reads. Both reads verified the same body after
an ordinary raw checkpoint and read-only or writable reopen. The body
and its receipt made the object readable; the canonical Pool root still
named its predecessor. This was not a mounted file publication.

| Test | Result |
| --- | --- |
| Stable frame, locator, and matching receipt | The body was invisible before placement. After the locator and actual Pool receipt were appended and synced, the exact logical bytes and receipt reopened. A subsequent raw checkpoint preserved them. |
| Locator without receipt | A valid, stable locator remained in the replayed Store index. An ordinary Pool lookup returned no bytes and a strict lookup refused. |
| Current receipt for another birth | Reopen observed the deliberately installed, valid receipt with the same key, member, payload length, and digest, but a different generation. Neither read returned body bytes. |
| Incorrect identity and media damage | Changing a locator's member, key, address, birth, length, checksum, or frame digest refused before publication without writing the image. Damage at the actual body address also refused after reopen. The canonical predecessor remained readable. |

Four locator tests, three allocation readmission tests, two earlier
range tests, and 38 raw-checkpoint tests passed on the disposable Linux
release build. The Rocq model checks that receipt absence, a mismatched
birth, or changed body bytes cannot satisfy exact read authority; it
does not model framing, checksum collision resistance, or power loss.

The trial uses a test-only raw record discriminator. The two Pool read
paths resolve it only after observing placement authority, then verify
its range, exact untransformed frame, and logical receipt digest. The
standalone Store lookup does not resolve it. No default media format,
reader, or allocator behavior changed on `master`. The trial does not
validate old-reader refusal, independent raw read leases, scrub or
reclaim interpretation of locators, or allocation with an in-flight
worker. Those paths must either share the exact interpretation or refuse
before the layout is usable by an ordinary mounted Pool. Do not copy the
trial's synchronous verification into the foreground owner critical
section. Next, connect a real filesystem content dependency and prove
both mounted read paths and terminal range custody. The
[mounted detached-chunk trial](MOUNTED-DETACHED-CHUNK.md) verifies the
ordinary mounted path, not independent read leases or worker custody.

| Item | Revision or SHA-256 |
| --- | --- |
| Raw carrier base | `0fdb79c9d` |
| Private runtime and tests | `e726ec845339cd510a256cb4ad486ccae3c3b57f` |
| Rocq locator model | `50924b1ca` |
| Five retained Linux logs (manifest) | `bbdd43826edbe0464b10126ba179cb7c507c6c64d2e25849c576d1f952275831` |
