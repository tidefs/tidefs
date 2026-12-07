# xfstests observation models

The [xfstests observation models](../../../proofs/xfstests/README.md) implement sequential
projections for copy-chain byte preservation, regular-file link counts under name
reuse, bounded symlink traversal, exact directory-name coverage after parallel creates,
create/unlink/stat histories and cleanup, access/modify/change timestamps across mount cycles,
zero-range contents and EOF, byte relocation across collapse, logical extent coverage,
DBM record identity across reopen, directory-stress worker
completion and quiescent cleanup, fsstress worker identity and dispatch counts,
and anonymous-file publication through a live descriptor. Their proof and runtime
boundaries are separate; neither is a crash oracle or a mounted support claim.
