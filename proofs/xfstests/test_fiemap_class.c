/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <assert.h>
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <sys/ioctl.h>

/* Return the first overlapping extent, as requested by fiemap_one(). Leave
 * both physical addresses zero: the checks have no placement requirement. */
static struct fiemap_extent records[] = {
    {.fe_logical = 0, .fe_length = 512},
    {.fe_logical = 512, .fe_length = 512},
};
static int query(int fd, unsigned long op, struct fiemap *fm)
{
    assert(fd == 7 && op == FS_IOC_FIEMAP && fm->fm_extent_count == 1);
    for (unsigned int i = 0; i < 2; i++) {
        struct fiemap_extent e = records[i];
        if (e.fe_logical < fm->fm_start + fm->fm_length &&
            fm->fm_start < e.fe_logical + e.fe_length) {
            fm->fm_extents[0] = e;
            fm->fm_mapped_extents = 1;
            break;
        }
    }
    return 0;
}
#define ioctl query
#include "fiemap_class.h"

int main(void)
{
    records[0].fe_flags = FIEMAP_EXTENT_UNKNOWN;
    records[1].fe_flags = FIEMAP_EXTENT_UNKNOWN | FIEMAP_EXTENT_LAST;
    assert(check_fiemap_class(7, 128, 896, DATA) == 0);
    assert(check_fiemap_class(7, 128, 896, HOLE) == 1);
    assert(check_fiemap_class(7, 1024, 1536, HOLE) == 0);
    records[1].fe_flags |= FIEMAP_EXTENT_UNWRITTEN;
    assert(check_fiemap_class(7, 128, 896, DATA) == 1);
    assert(check_fiemap_class(7, 512, 896, UNWRITTEN) == 0);
    records[1].fe_flags |= FIEMAP_EXTENT_DELALLOC;
    assert(check_fiemap_class(7, 512, 896, UNWRITTEN) == 2);
    puts("FIEMAP logical class: unknown location accepted; wrong class rejected; delayed allocation inconclusive");
}
