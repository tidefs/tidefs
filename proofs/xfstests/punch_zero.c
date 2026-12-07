/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/falloc.h>
#include <string.h>
#include "fiemap_class.h"
#include "pool_fixture.h"

static int edit_range(int fd, unsigned int b, int op, unsigned int offset)
{
    size_t size = 3*b;
    unsigned char *expected = malloc(size), *seen = malloc(size);
    struct stat before, after;
    int rc = 2;
    if (!expected || !seen) goto out;
    memset(expected, 'A', b); memset(expected+b, 'B', b); memset(expected+2*b, 'C', b);
    if (pwrite(fd, expected, size, 0) != (ssize_t)size || fstat(fd, &before) ||
        before.st_size != (off_t)size || before.st_blocks != (blkcnt_t)(size/512) ||
        pread(fd, seen, size, 0) != (ssize_t)size || memcmp(seen, expected, size) ||
        check_fiemap_class(fd, offset, offset+b, DATA) != 0) {
        fprintf(stderr, "three written blocks not observed\n"); goto out;
    }
    int ret = fallocate(fd, FALLOC_FL_KEEP_SIZE | op, offset, b);
    fprintf(stderr, "%s %u bytes at %u: %s\n", op == FALLOC_FL_PUNCH_HOLE ? "punch" : "zero", b, offset,
            ret ? strerror(errno) : "success");
    enum block_kind want = ret ? DATA : op == FALLOC_FL_PUNCH_HOLE ? HOLE : UNWRITTEN;
    /* A successful partial-block edit has a byte/EOF contract here, not a
     * prescribed allocation policy. A refusal must preserve the initial map. */
    int check_allocation = ret || offset == b;
    if (!ret) memset(expected+offset, 0, b);
    if (fstat(fd, &after)) goto out;
    if (after.st_size != before.st_size ||
        (check_allocation && after.st_blocks != before.st_blocks - (want == HOLE ? (blkcnt_t)(b/512) : 0))) {
        fprintf(stderr, "wrong EOF or allocation count\n"); rc = 1; goto out;
    }
    if (pread(fd, seen, size, 0) != (ssize_t)size) goto out;
    if (memcmp(seen, expected, size)) { fprintf(stderr, "wrong bytes\n"); rc = 1; goto out; }
    rc = check_allocation ? check_fiemap_class(fd, offset, offset+b, want) : 0;
    if (rc == 1) fprintf(stderr, "wrong FIEMAP for edited range\n");
    if (!rc && ret) rc = 2; /* Consistent refusal, not a successful edit. */
out:
    free(seen); free(expected);
    return rc;
}

static int punch(int fd, unsigned int b) { return edit_range(fd, b, FALLOC_FL_PUNCH_HOLE, b); }
static int zero(int fd, unsigned int b) { return edit_range(fd, b, FALLOC_FL_ZERO_RANGE, b); }
static int partial_punch(int fd, unsigned int b) { return edit_range(fd, b, FALLOC_FL_PUNCH_HOLE, b/2); }
static int partial_zero(int fd, unsigned int b) { return edit_range(fd, b, FALLOC_FL_ZERO_RANGE, b/2); }

int main(int argc, char **argv)
{
    const pool_check checks[] = {punch, zero, partial_punch, partial_zero};
    return run_pool_checks(argc, argv, checks, sizeof(checks)/sizeof(checks[0]));
}
