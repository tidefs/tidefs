/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include "fiemap_one.h"
#include <string.h>
#include "pool_fixture.h"

/* Observe the returned tuple, which can extend beyond the requested range. */
static int last_at(int fd, uint64_t start, uint64_t len, uint64_t tail, uint64_t limit)
{
    struct fiemap_extent e;
    if (fiemap_one(fd, start, len, &e) != 1 || e.fe_logical > start ||
        e.fe_logical + e.fe_length <= start || e.fe_logical + e.fe_length > limit)
        return 2;
    uint64_t end = e.fe_logical + e.fe_length;
    printf("query=%llu+%llu returned_end=%llu tail=%llu flags=%#x\n",
           (unsigned long long)start, (unsigned long long)len,
           (unsigned long long)end, (unsigned long long)tail, e.fe_flags);
    return !!(e.fe_flags & FIEMAP_EXTENT_LAST) != (end == tail);
}

static int paging(int fd, unsigned int b)
{
    uint64_t second = 3*b, tail = 4*b, eof = 6*b;
    char *data = malloc(b);
    if (!data) return 2;
    memset(data, 'F', b);
    int ready = pwrite(fd, data, b, 0) == (ssize_t)b &&
                pwrite(fd, data, b, second) == (ssize_t)b &&
                ftruncate(fd, eof) == 0 && fsync(fd) == 0;
    free(data);
    struct fiemap_extent e;
    /* Establish the real final mapped byte and empty suffix before comparing
     * any flag. EOF alone is not evidence that a later mapping exists. */
    if (!ready || fiemap_one(fd, tail, eof-tail, &e) != 0 ||
        fiemap_one(fd, tail-1, 1, &e) != 1 || e.fe_logical > tail-1 ||
        e.fe_logical + e.fe_length != tail) return 2;
    int rc = last_at(fd, 0, b, tail, second);             /* short request */
    if (!rc) rc = last_at(fd, 0, eof, tail, second);      /* short result buffer */
    if (!rc) rc = last_at(fd, second, 1, tail, tail);     /* possibly clipped */
    if (!rc) rc = last_at(fd, tail-1, eof-tail+1, tail, tail); /* trailing hole */
    return rc;
}

int main(int argc, char **argv)
{
    const pool_check checks[] = {paging};
    return run_pool_checks(argc, argv, checks, 1);
}
