# Overlapping Linux loop members at Pool creation

Run this test only on an authorized Linux QA host with permission to allocate
loop devices. It needs Python 3.11 or later, `losetup`, `blockdev`, `sfdisk`,
`udevadm`, and about 1.5 GiB of scratch space. Pass the installed `tidefsctl`
and an empty directory you own with mode `0700`. Do not pass real devices.

```sh
python3 -I validation/loop-create-overlap/run.py "$CLI" "$SCRATCH"
```

The test creates and uses only its own disposable images and loop devices.
It checks that `pool create --zero --no-mount --redundancy replicated=2`
refuses two overlapping maps of the same inode in both orders, a loop and its
own partition, a partition and a different loop, and a loop and its backing
inode passed directly. It compares the digest of the entire image before and
after each refusal. Adjacent ranges must still create an exported Pool that
an offline status query can read. The test detaches its loops and leaves the
backing images in scratch for diagnosis.

Exit zero with `LOOP-CREATE-OVERLAP-PASS` is the acceptance result. This test
does not certify arbitrary stacked devices, independent failure domains,
or concurrent privileged changes to loop mappings.
