/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <stdlib.h>
#include <sys/uio.h>
#include <linux/fs.h>
#include "pool_fixture.h"
#include "write_image.h"

static int position(int fd, unsigned int b)
{
    /* Both inherited O_APPEND and the per-write overrides. All four calls
     * specify offset zero and must leave the open description's cursor alone. */
    static const struct { int flags; int at_eof; } cases[] = {
        {RWF_NOAPPEND, 0}, {0, 1}, {RWF_APPEND, 1}, {0, 0},
    };
    size_t size = 2*b, request = 5*b; /* aligned read through expected EOF, even after a short append */
    unsigned char *want = malloc(4*b);
    void *data = NULL;
    long page = sysconf(_SC_PAGESIZE);
    char name[64];
    struct stat held, reopened;
    int direct = -1, rc = 2;
    if (!want || page <= 0 || posix_memalign(&data, b > (size_t)page ? b : (size_t)page, request)) goto out;
    for (size_t i = 0; i < size; i++) want[i] = 1 + i%79;
    if (pwrite(fd, want, size, 0) != (ssize_t)size || fsync(fd) || check_write_image(fd, want, data, size, request)) {
        fprintf(stderr, "initial file not established\n"); goto out;
    }
    snprintf(name, sizeof(name), "/proc/self/fd/%d", fd);
    direct = open(name, O_RDWR | O_DIRECT | O_APPEND | O_CLOEXEC);
    if (direct < 0) { perror("open O_DIRECT"); goto out; }
    if (fstat(fd, &held) || fstat(direct, &reopened) || held.st_dev != reopened.st_dev ||
        held.st_ino != reopened.st_ino || lseek(direct, b, SEEK_SET) != (off_t)b) goto out;
    for (size_t j = 0; j < sizeof(cases)/sizeof(cases[0]); j++) {
        rc = 2;
        int flags = fcntl(direct, F_GETFL);
        if (flags < 0) goto out;
        if (j == 2) {
            if (fcntl(direct, F_SETFL, flags & ~O_APPEND)) goto out;
            flags = fcntl(direct, F_GETFL);
        }
        if (flags < 0 || !(flags & O_DIRECT) || !!(flags & O_APPEND) != (j < 2)) goto out;
        memset(data, 0xa0+j, b);
        struct iovec v = {.iov_base = data, .iov_len = b};
        ssize_t n = pwritev2(direct, &v, 1, 0, cases[j].flags);
        off_t cursor = lseek(direct, 0, SEEK_CUR);
        if (cursor < 0) goto out;
        if (cursor != (off_t)b || n > (ssize_t)b) {
            fprintf(stderr, "case %zu: wrong cursor or write count\n", j); rc = 1; goto out;
        }
        if (n > 0) {
            size_t at = cases[j].at_eof ? size : 0;
            memcpy(want+at, data, (size_t)n);
            if (cases[j].at_eof) size += (size_t)n;
        }
        /* Sample buffered bytes before the direct read can trigger writeback.
         * A contradiction in either view survives an unavailable peer. */
        int buffered = check_write_image(fd, want, data, size, request);
        int direct_view = check_write_image(direct, want, data, size, request);
        if (buffered || direct_view) {
            static const char *const result[] = {"match", "mismatch", "unavailable"};
            fprintf(stderr, "case %zu: pwritev2 returned %zd; buffered=%s direct=%s\n",
                    j, n, result[buffered], result[direct_view]);
            rc = buffered == 1 || direct_view == 1 ? 1 : 2;
            goto out;
        }
        if (n != (ssize_t)b) { fprintf(stderr, "case %zu: write incomplete (%zd)\n", j, n); rc = 2; goto out; }
    }
    rc = 0;
out:
    if (direct >= 0 && close(direct)) rc = 2;
    free(data); free(want);
    return rc;
}

int main(int argc, char **argv)
{
    const pool_check checks[] = {position};
    return run_pool_checks(argc, argv, checks, 1);
}
