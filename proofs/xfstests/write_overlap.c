/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <stdlib.h>
#include <string.h>
#include "pool_fixture.h"
#include "write_image.h"

/* A short write may commit a prefix. A refusal must not report success here
 * just because the old image survived. Work only through the held fixture. */
static int overlap(int fd, unsigned int b)
{
    /* First overwrite across a block boundary, then overwrite the old tail
     * and extend EOF. Distinct patterns make either untouched edge visible. */
    size_t size = 2*b, capacity = 3*b, offsets[] = {b-7, 2*b-11};
    unsigned char *want = malloc(capacity), *seen = malloc(capacity), *data = malloc(b);
    int rc = 2;
    if (!want || !seen || !data) goto out;
    for (size_t i = 0; i < size; i++) want[i] = 1 + i%79;
    if (pwrite(fd, want, size, 0) != (ssize_t)size || fsync(fd) || check_write_image(fd, want, seen, size, size)) {
        fprintf(stderr, "initial file not established\n"); goto out;
    }
    for (size_t j = 0; j < sizeof(offsets)/sizeof(offsets[0]); j++) {
        for (size_t i = 0; i < b; i++) data[i] = 81 + 80*j + i%79;
        ssize_t n = pwrite(fd, data, b, (off_t)offsets[j]);
        if (n > (ssize_t)b) { fprintf(stderr, "invalid write count\n"); rc = 1; goto out; }
        if (n > 0) {
            memcpy(want+offsets[j], data, (size_t)n);
            if (size < offsets[j]+(size_t)n) size = offsets[j]+(size_t)n;
        }
        rc = check_write_image(fd, want, seen, size, size);
        if (rc) goto out;
        if (n != (ssize_t)b) { fprintf(stderr, "write incomplete: %zd/%u\n", n, b); rc = 2; goto out; }
        if (fsync(fd)) { perror("fsync"); rc = 2; goto out; }
        rc = check_write_image(fd, want, seen, size, size);
        if (rc) goto out;
    }
out:
    free(data); free(seen); free(want);
    return rc;
}

int main(int argc, char **argv)
{
    const pool_check checks[] = {overlap};
    return run_pool_checks(argc, argv, checks, 1);
}
