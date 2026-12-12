# Verify touched plain units on a held raw member

A private Linux singleton fixture read exact byte ranges from a 1 MiB
plain raw record without verifying its untouched 128 KiB units. The
existing mounted read already reuses the compact checksum from an
unchanged frame. The remaining production checks use different inputs
or domains, so this trial does not remove them from that read path.

The fixture selects a Pool root with the exact indexed location, a digest
of the header, footer and trailer, and one digest per unit. It checks
the frame bounds before issuing I/O on the held raw member. For a request
that crosses a unit boundary, it reads both complete units in one
positioned transfer and returns the requested slice only after both
verify. The fixture checks the current root receipt before delivering
any bytes. The raw pin protects addresses; it does not authorize replies.

On disposable Linux media the three focused tests passed. The reader
refused damage in the envelope or in a touched unit, even outside the
requested slice. An untouched unit's damage affected neither the exact
partial reply nor its authorization; the strict whole-record read and
a partial read of that damaged unit refused. After a successor root was
selected, the held predecessor's bytes still verified, but the reply
callback was not invoked. A fresh reader and a read-only reopen returned
the successor's exact bytes.

The reader is test-only. It does not change the ordinary FUSE path, the
receipt or scrub contracts, or the on-media format. The existing mapping
geometry and extent read proofs describe the bounds and authority rules;
the Linux tests exercise the implementation. No throughput was measured.
The next test needs a mounted mapping that publishes these witnesses and
keeps the pin through a live-view reply. Charge its metadata and write
costs in the matched comparison as well as read throughput.

| Item | Revision or SHA-256 |
| --- | --- |
| Source base | `bc1e6f5b7156fe14cda2f4db7242a2d88149636d` |
| Linux trial tip | `8ea67bcf77ece98c32ee43495a6808afd6a08b9c` |
| Linux test log | `748710b093c4808a0cd9558610f3ab041b912c4d69fce19aea5e8e1017e73ada` |
