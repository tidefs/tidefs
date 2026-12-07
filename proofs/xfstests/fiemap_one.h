/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_XFSTESTS_FIEMAP_ONE_H
#define TIDEFS_XFSTESTS_FIEMAP_ONE_H
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>

/* Transport only: 0 means no mapping, 1 means one usable tuple, -1 no
 * observation. Which range, flags or gaps constitute a failure is row policy. */
static int fiemap_one(int fd, uint64_t start, uint64_t length, struct fiemap_extent *extent)
{
    struct fiemap *fm = calloc(1, sizeof(*fm) + sizeof(*extent));
    if (!fm) return -1;
    fm->fm_start = start;
    fm->fm_length = length;
    fm->fm_extent_count = 1;
    int n = -1;
    if (ioctl(fd, FS_IOC_FIEMAP, fm)) {
        perror("FS_IOC_FIEMAP");
    } else if (fm->fm_mapped_extents == 0) {
        n = 0;
    } else if (fm->fm_mapped_extents == 1) {
        *extent = fm->fm_extents[0];
        if (extent->fe_length && extent->fe_length <= UINT64_MAX - extent->fe_logical) n = 1;
    }
    free(fm);
    return n;
}
#endif
