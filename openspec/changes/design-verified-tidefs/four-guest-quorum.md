# Leader loss with a live reader on a fourth guest

A majority can replace a stopped leader without releasing its outstanding read
grant. This check puts each voter on a separate Linux kernel and both holders
on a fourth guest. It uses the pool's TLS voter transport and holder services,
not the in-process Raft test network.

## What the client checks

1. Write a random 4 KiB block, obtain a committed receipt, and return the
   write grant. Under a new read grant, stage a read of that block without
   copying it to the caller. Queue the next writer and observe `Draining`.
2. Stop the VM that issued the waiting ticket. After the host confirms the
   stop, contact only the two survivors. The new leader must report the same
   ticket. Publishing the old read must fail and leave its destination intact.
3. Drain the reader. Even with a local return permit, retrying the writer must
   still produce `Waiting`. Deliver the permit, acquire the writer grant,
   read the original block through the new leader, and commit a new write.
4. Stop the other surviving voter, leaving the new leader reachable. A fresh
   authority-backed read must fail without modifying its buffer. A new write
   must not receive a commit receipt. A missing receipt is an unknown outcome,
   not a promise that the log contains no pending entry.

The host acknowledges a stop only after it has reaped that VM runner by
`SIGKILL` and disconnected its private Ethernet port. It counts TCP packets by
port and direction, including replies, without recording payloads. It checks
bidirectional traffic between the surviving voters after the first stop and
between the client and the sole voter after the second. The Rust client checks
the authenticated results; the counters do not establish commit or leadership.

## Run with disposable guests

Build `socket_quorum` for your guest architecture (`cargo test --locked -p
tidefs-pool-log --test socket_quorum --no-run`). Generate credentials on a
trusted provisioning machine. Keep this directory and the guest images private:

```sh
export TIDEFS_TEST_PROVISION_DIR=$(mktemp -d)
cargo test --locked -p tidefs-pool-log --test socket_quorum -- \
  --ignored --exact process_trio::four_guest::provision
```

Give each guest **only** its own `guestN.bundle`. On a private Ethernet link,
assign `192.0.2.N/24` to guest N and bring up loopback. Voters 1–3 listen on
TCP 19201 (Raft) and 19202 (holder RPC). Each has its own service and voter
keys, the public roster, and its own empty writable filesystem. Guest 4 has
only holder keys and public service pins. It has no voter handle or access to
any voter filesystem. The first voter bootstraps the static three-voter group.

On each guest set `TIDEFS_TEST_GUEST_BUNDLE` to the local file. Run the tests
in the foreground with a writable current directory and `TMPDIR` on a local
filesystem supporting locks, atomic rename, and fsync. No RDMA or ublk device
is needed. The `socket_quorum` test binary takes these arguments:

```sh
# Each voter guest (the private bundle selects the slot)
socket_quorum --ignored --exact process_trio::four_guest::voter --nocapture
# Holder guest, with an independent bidirectional serial console
socket_quorum --ignored --exact process_trio::four_guest::client::takeover --nocapture
```

The test-only serial lines `S9-STOP-VOTER N` and `STOPPED N` synchronize the
fault; they are not cluster RPCs. The [private-link runner](../../../crates/tidefs-pool-log/tests/four_guest/private_link.py)
starts and stops only its own four VM processes. Its companion `boot.m` targets
Apple Silicon and the Virtualization framework. Compile it with `clang -fobjc-arc
-framework Foundation -framework Virtualization` and sign the local executable
with the `com.apple.security.virtualization` entitlement. Supply a compatible
Linux kernel and four initrds named `guest1.gz` through `guest4.gz`. Each initrd
must configure its private address, print `S9-BOOT-ID=$(cat /proc/sys/kernel/random/boot_id)`
with `echo`, and run the matching test on the serial console. On exit, print
`S9-QUORUM-EXIT=$?` and power off. Pass the boot executable, kernel, image
directory and a **new** log directory to `private_link.py` in that order.

## Scope

The check passed in four fresh four-VM runs. Both surviving voters served
as replacement leader in at least one run. Each guest used separate RAM-backed ext4 storage on the same physical
host. The experiment covers loss of guest kernels, an election across a real
private virtual link, grant return, and refusal without a majority. It does
not cover persisted-volume restart, rejoining a failed voter, a network
partition with a still-running old leader, independent physical power or disk
failures, or a time bound for failover. It does not combine RDMA with quorum
loss; the [reader transport test](two-guest-rxe.md) exercises that data path
separately. The existing delegation models describe grant retention and return;
they do not prove the Raft implementation or this hypervisor.
