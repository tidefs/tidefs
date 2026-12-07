/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Guest-only witness: inspect the returned byte ranges, not xfs_io's sectors. */
#define _GNU_SOURCE
#include <fcntl.h>
#include "fiemap_one.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "pool_fixture.h"
#include <unistd.h>

/* Return 1 only for a complete contradictory record, 2 for no witness. */
static int query(int fd, unsigned int block, size_t start, size_t length,
                 int *saw_unaligned)
{
    struct fiemap_extent record;
    int rc = 2;
    if (fiemap_one(fd, start, length, &record) != 1) {
        fprintf(stderr, "no single returned extent covering offset %zu\n", start);
    } else {
        const struct fiemap_extent *e = &record;
        printf("query=%zu+%zu block=%u logical=%llu physical=%llu length=%llu flags=%#x\n",
               start, length, block, e->fe_logical, e->fe_physical, e->fe_length, e->fe_flags);
        if (e->fe_logical <= start && start - e->fe_logical < e->fe_length) {
            int unaligned = (e->fe_logical % block || e->fe_physical % block || e->fe_length % block);
            rc = unaligned && !(e->fe_flags & FIEMAP_EXTENT_NOT_ALIGNED) ? 1 : 0;
            *saw_unaligned |= unaligned;
            if (rc) fprintf(stderr, "unaligned returned extent lacks FIEMAP_EXTENT_NOT_ALIGNED\n");
        }
    }
    return rc;
}

static int alignment(int fd, unsigned int b)
{
    char *data = malloc(b);
    int rc = 2, saw_unaligned = 0;
    if (!data) goto out;
    memset(data, 'F', b);
    if (write(fd, data, b) != (ssize_t)b || fsync(fd)) { perror("write fixture"); goto out; }
    rc = query(fd, b, 0, b, &saw_unaligned);
    if (!rc) rc = query(fd, b, 1, 1, &saw_unaligned);
    if (!rc && !saw_unaligned) {
        fprintf(stderr, "only aligned records returned; unaligned case not exercised\n");
        rc = 2;
    }
out:
    free(data);
    return rc;
}

int main(int argc, char **argv)
{
    const pool_check checks[] = {alignment};
    return run_pool_checks(argc, argv, checks, 1);
}
