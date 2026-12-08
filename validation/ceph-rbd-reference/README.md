# Single-VM Ceph RBD reference

Run only as root on a disposable Linux QA VM with Ceph 19.2.3, the kernel
RBD and loop modules, `iproute2`, Python 3 and a C compiler. Budget at least
9 GiB available RAM and 8 GiB free disk at startup. From the repository:

```sh
git show 67a1bc158:validation/clustered-ublk-cut/consumer.c > /tmp/ceph-exact-consumer.c
validation/ceph-rbd-reference/run.sh /path/to/NEW-output /tmp/ceph-exact-consumer.c
```

The runner creates a private network namespace, three monitors, one manager
and three BlueStore OSDs on new direct-I/O loop files. CephX and secure
Messenger v2 stay enabled. The test pool must have `size=3`, `min_size=2`,
all PGs `active+clean`, and three acting OSDs for the written object. The
runner flushes three known blocks, closes the writable mapping, reopens with
a separate read-only credential, and verifies the bytes before timing the
exact direct reads. It stops its daemons and removes its mappings and
namespace. Output includes private keys and disposable data; do not publish
it. No external block device is used.

The `hot` and `miss` output names come from the shared TideFS consumer. For
RBD they mean same-block and alternating-block conditioning, respectively;
they do not establish which Ceph cache supplied the read. The runner does
not model separate host failures or match the nested TideFS topology. It is
a carrier and workload check, not a performance or durability comparison.
