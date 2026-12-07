/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/falloc.h>
#include "pool_fixture.h"

/* 0: exact sparse fixture, 1: contradiction, 2: observation unavailable. */
static int check_sparse_image(int fd, off_t size, unsigned char first)
{
    struct stat after;
    unsigned char buf[1024];
    if (fstat(fd, &after)) { perror("observe sparse fixture"); return 2; }
    if (after.st_size != size || after.st_blocks != 1) {
        fprintf(stderr, "expected EOF %lld and one block, saw EOF %lld and %lld blocks\n",
                (long long)size, (long long)after.st_size, (long long)after.st_blocks);
        return 1;
    }
    for (off_t pos = 0; pos < after.st_size;) {
        off_t left = after.st_size - pos;
        size_t n = left < (off_t)sizeof(buf) ? (size_t)left : sizeof(buf);
        if (pread(fd, buf, n, pos) != (ssize_t)n) return 2;
        for (size_t i = 0; i < n; ++i) {
            off_t at = pos + (off_t)i;
            unsigned char expected = at == 0 ? first : at == size - 1 ? 'B' : 0;
            if (buf[i] != expected) {
                fprintf(stderr, "unexpected byte at %lld\n", (long long)at);
                return 1;
            }
        }
        pos += (off_t)n;
    }
    return 0;
}

/* Two live bytes share one unit in K7's aggregate st_blocks accounting.
 * Collapse a whole filesystem block, but remove only one of those bytes. */
static int collapse_blocks(int fd, unsigned int b)
{
    const off_t size = (off_t)(2*b+1);
    if (pwrite(fd, "A", 1, 0) != 1 || pwrite(fd, "B", 1, 2*b) != 1 ||
        fsync(fd) || check_sparse_image(fd, size, 'A') != 0) {
        fprintf(stderr, "two sparse bytes with one charged block not observed\n");
        return 2;
    }
    if (fallocate(fd, FALLOC_FL_COLLAPSE_RANGE, 0, b)) {
        fprintf(stderr, "collapse refused: errno=%d\n", errno);
        if (check_sparse_image(fd, size, 'A') == 1) {
            fprintf(stderr, "refused collapse changed file bytes, EOF or block count\n");
            return 1;
        }
        return 2; /* No successful collapse witnessed. */
    }
    return check_sparse_image(fd, size - b, 0);
}

int main(int argc, char **argv)
{
    const pool_check checks[] = {collapse_blocks};
    return run_pool_checks(argc, argv, checks, 1);
}
