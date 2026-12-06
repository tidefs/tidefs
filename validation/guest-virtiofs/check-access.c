/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <grp.h>
#include <stdio.h>
#include <unistd.h>

static int expect(const char *path, int mask, int expected)
{
    errno = 0;
    int rc = access(path, mask);
    int actual = errno;
    if (
#include "probe-access-result.inc"
    ) return 0;
    fprintf(stderr, "access(%s, %d): rc=%d errno=%d, expected %d\n", path, mask, rc, actual, expected);
    return 1;
}

/* Runs as its own guest process. PID 1 never changes credentials. */
int main(int argc, char **argv)
{
    if (argc != 4) return 2;
    const char *root = argv[1], *file = argv[2], *absent = argv[3];
    if (getuid() != 0 || geteuid() != 0 || getgid() != 0 || getegid() != 0) return 1;
    if (
#include "probe-owner-access.inc"
    ) return 1;

    if (setgroups(0, NULL) || setgid(65534) || setuid(65534)) {
        perror("drop guest access-probe credentials"); return 1;
    }
    if (getuid() != 65534 || geteuid() != 65534 || getgid() != 65534 || getegid() != 65534 ||
        getgroups(0, NULL) != 0) return 1;
    /* A non-owner can traverse the initramfs and read the control file. */
    if (expect("/bin/busybox", R_OK, 0)) return 1;
    return
#include "probe-other-access.inc"
    ;
}
