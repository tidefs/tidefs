/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <stdlib.h>
#include <string.h>
#include "pool_fixture.h"

/* Byte and EOF witness on the same descriptor throughout. K7 counts mapped
 * bytes in 512-byte units; sparse growth must not raise that count. */
static int image(int fd, const unsigned char *expected, unsigned char *seen,
                 size_t size, size_t mapped)
{
    struct stat st;
    if (fstat(fd, &st)) { perror("fstat"); return 2; }
    if (st.st_size != (off_t)size || st.st_blocks != (blkcnt_t)((mapped+511)/512)) {
        fprintf(stderr, "wrong EOF or block count: %lld bytes, %lld blocks\n",
                (long long)st.st_size, (long long)st.st_blocks);
        return 1;
    }
    if (pread(fd, seen, size, 0) != (ssize_t)size) return 2;
    if (memcmp(seen, expected, size)) { fprintf(stderr, "wrong file bytes\n"); return 1; }
    return 0;
}

static int regrow(int fd, unsigned int b)
{
    size_t size = 3*b, cut = b+17;
    unsigned char *expected = malloc(size), *seen = malloc(size);
    int rc = 2;
    if (!expected || !seen) goto out;
    for (size_t i = 0; i < size; i++) expected[i] = 1 + i%251;
    if (pwrite(fd, expected, size, 0) != (ssize_t)size || fsync(fd) ||
        image(fd, expected, seen, size, size)) {
        fprintf(stderr, "written fixture not established\n"); goto out;
    }
    if (ftruncate(fd, cut)) {
        perror("shrink");
        rc = image(fd, expected, seen, size, size);
        if (!rc) rc = 2;
        goto out;
    }
    rc = image(fd, expected, seen, cut, cut);
    if (rc) goto out;
    if (ftruncate(fd, size)) {
        perror("regrow");
        rc = image(fd, expected, seen, cut, cut);
        if (!rc) rc = 2;
        goto out;
    }
    memset(expected+cut, 0, size-cut);
    rc = image(fd, expected, seen, size, cut);
out:
    free(seen); free(expected);
    return rc;
}

int main(int argc, char **argv)
{
    const pool_check checks[] = {regrow};
    return run_pool_checks(argc, argv, checks, 1);
}
