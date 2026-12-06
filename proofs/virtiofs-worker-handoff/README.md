# Start a single read-only virtiofs worker

`tidefs-virtiofs-worker` serves one connection from an ARM64 Linux guest's VMM. It does not listen on a public socket, select a VM, or start QEMU. A trusted Linux supervisor must choose the export and provide the connection and RAM file independently of the vhost-user messages.

Build the executable with `cargo build --locked -p tidefs-guest-ring --features canonical-lookup --bin tidefs-virtiofs-worker`. Pass these arguments in order:

```text
MEMBER_PATH POOL_ID MEMBER_ID DATASET_ID MIN_GENERATION VMM_PID GUEST_UID GUEST_GID GPA LENGTH FILE_OFFSET MAX_NODES [--expected-root-digest DIGEST]
```

To require the root you inspected, pass the 64-hex-digit `root_digest` from `pool status`. This checks the verified tip under the shared member lock, after queue setup but before the worker processes any posted filesystem request. On mismatch the worker exits without serving file data; a guest-side read-only mount marker alone does not establish that the worker accepted the root. Omitting the option keeps the generation floor alone.

The three IDs are 16 bytes each, encoded as 32 hex digits. Use decimal integers for the other numeric fields. `GPA`, `LENGTH` and `FILE_OFFSET` describe the approved RAM window in bytes. `GUEST_UID` and `GUEST_GID` describe the guest file owner, not the host VMM credentials. Protect the member path and its parent directories against replacement by untrusted processes.

1. Start the intended VMM and retain its process identity in the worker's PID namespace. If it is your child, do not reap it before the worker checks its PID; the mounted test keeps it unreaped until the worker exits. Do not copy the expected PID from the incoming socket. The peer check identifies the process at connection time, not one that obtains the socket later.
2. Give the worker one endpoint of a private Unix `SOCK_SEQPACKET` socket pair as standard input. From the other endpoint send one `TFS1` packet (four literal bytes, no newline) with exactly two `SCM_RIGHTS` descriptors, in order: the connected, blocking Unix stream to the VMM and the independently approved RAM file. The file needs grow and shrink seals. The worker does not add seals. Do not pass the supervisor endpoint to the VMM.
3. Supervise the worker and VMM with your own deadline. A successful worker exits zero and writes `TIDEFS-BASES <hiprio> <requests>` to stdout. A rejected handoff or disconnect before activation is not a successful export. Start a fresh worker and handoff for another attachment.

After handoff, the worker gives vhost-user negotiation one ten-second deadline. Reads, capability replies, and completed setup messages share it. A shorter socket timeout supplied by a library caller shortens the budget. Expiry closes the setup receiver and drops pending descriptors. This deadline does not limit an active mount or bound time spent waiting for the supervisor handoff. The [deadline model](../virtiofs-setup-deadline/Deadline.v) checks the decision at each observed time, not Linux scheduling latency.

The [Rocq model](Handoff.v) proves that a rejected guard cannot delegate, that a handoff delegates at most once, and that delegation preserves the supplied selection and descriptors. The [checker](../virtiofs-lookup-reply/check.py) compares the model's six emitted checks with the code the worker compiles. The kernel supplies socket credentials, descriptor identity and seals; the proofs do not establish those facts or verify the supervisor. The backend still compares the VMM's advertised RAM object and window with the authorized ones before mapping it.

The [mounted test](../../validation/guest-virtiofs/README.md) runs the worker as a separate process. Its Linux rejection test runs without QEMU and checks that rejected handoffs consume no bytes from the VMM stream.

### Grant unlink permission

The positional form above always opens a read-only namespace. To grant unlink permission, the trusted supervisor appends `--allow-unlink HEX_ROOT_DIGEST` (64 hex digits). This is an exclusive attachment: successful activation publishes a new ownership generation, even if the guest never unlinks a file. The worker checks the selected root and filesystem under the same exclusive lock before it changes the member. A stale digest refuses activation. Never use this mode to inspect an evidence image.

Only the configured guest UID/GID pair may unlink a regular file from the canonical root. Existing file descriptors remain readable after last unlink. `fsync` on this attachment checks a held file or directory through the storage backend; a read-only sync shortcut is not sufficient. Other mutations are unsupported, and unsupported request shapes may end the session. A lost reply is not permission to replay an unlink against a subsequently recreated name.

### Grant rename permission

Use `--allow-rename HEX_ROOT_DIGEST` **instead of** `--allow-unlink` to authorize renames between regular-file names in the same canonical root. The same exclusive lock, exact-root check and guest UID/GID restriction apply. The two flags cannot be combined. A rename-only guest cannot call `unlink`, but **it can remove the last name of a destination file by replacing it**. Do not grant rename if existing destinations must be protected. `RENAME_NOREPLACE` protects an existing destination for that particular request; it is not an export-wide policy.

Ordinary replacement, `RENAME_NOREPLACE`, and `RENAME_EXCHANGE` use the host namespace writer. The worker does not emulate replacement with an unlink followed by a move. A lost reply still has an unknown outcome; inspect the recovered namespace rather than retrying blindly. File creation and data writes remain unsupported.

### Grant writes to existing files

Append `--allow-write HEX_ROOT_DIGEST` instead of either namespace grant. The worker takes exclusive custody of the selected filesystem. The configured guest owner can open existing regular files for reading, writing, or both. The root directory stays read-only. This grant does not allow creation, rename, or unlink. Opening a file for append or truncation is unsupported.

Each write must match the inode and access mode of a live handle. The worker copies at most one page of input from the guest before calling the canonical file writer; it returns a byte count only after the writer succeeds. The current single-frame file format holds at most 4,032 bytes per file. A write ending beyond that limit returns `EFBIG`. `fsync` on a writable handle checks the storage backend; guest writeback caching is not negotiated.

### Resize through an open file descriptor

Use `--allow-resize HEX_ROOT_DIGEST` to permit `ftruncate` on existing regular files. This is a separate grant: a resize-only worker rejects `pwrite`, and a worker started with `--allow-write` rejects `ftruncate`. Path-based `truncate`, truncation on open, and changes to other attributes are not supported.

The guest owner must supply a live writable handle for the named inode. The worker accepts only the size and file-handle fields, plus an optional lock-owner token that conveys no authority. The shared writer verifies the old file, preserves the retained prefix, and fills new bytes with zeros. The 4,032-byte limit applies even when extending from an empty file. After the resize, the worker reads inode metadata for the reply; the requested size alone is not proof of success.

### Give an existing file another name

Start the worker with `--allow-link HEX_ROOT_DIGEST` for hard links within the exported root. The guest must already hold a lookup reference to the source file. The new name must be unused; an occupied name returns `EEXIST`. This grant does not allow unlink, rename, or file writes.

The worker checks lookup-reference capacity before changing storage. A successful entry reply adds one reference to the existing inode, not another inode. A rejected request adds none. If the worker loses the reply after committing the name, inspect the recovered directory before retrying.

### Combine operations on one export

Pass `--allow-ops resize,write,rename HEX_ROOT_DIGEST` to authorize all three operations in one attachment. The list can contain `create`, `resize`, `write`, `rename`, `link`, and `unlink`. Unknown names, repeated names and empty entries are errors. Omitting the grant still selects a read-only export. The `--allow-NAME` forms continue to grant one operation each.

Grants apply to the exported root, not to particular paths or an enforced sequence of calls. In particular, `rename` includes replacement: omitting `unlink` does not prevent a rename from displacing its destination. The supervisor must choose the operations and trusted root digest; the guest cannot add either. To replace a file using an existing staging file, sync the staging file after writing it, rename it over the destination, then sync the parent directory. This profile does not create the staging file.

### Create an exclusive regular file

Use `--allow-ops create,write HEX_ROOT_DIGEST` to let the guest open a new file in the exported root with `O_CREAT|O_EXCL|O_RDWR` and mode `0600`. The returned descriptor can write the file immediately. `--allow-create` alone permits a read-only create with mode `0400`; it does not grant writes. The effective mode after umask must match the export's owner-only mode. Nonexclusive creation, creation with append or truncate, and creation outside the root are not supported.

The worker checks capacity for both the open handle and the lookup reference before asking storage to create the file. A successful response supplies both. An occupied name is never replaced. If the response is lost after storage commits, inspect the name before retrying; failure to receive a descriptor does not prove that the name is absent.
