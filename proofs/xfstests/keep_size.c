/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/falloc.h>
#include "fiemap_one.h"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "pool_fixture.h"

enum coverage { EMPTY, FULL, GAP, UNOBSERVED };

/* Query the entire post-EOF block, not just its first byte. A gap is not
 * an empty map: even a partial allocation after refusal is significant. */
static enum coverage mapped(int fd, uint64_t start, uint64_t end)
{
    uint64_t pos = start;
    enum coverage result = UNOBSERVED;
    for (unsigned int i = 0; i < 64; i++) {
        struct fiemap_extent record;
        int n = fiemap_one(fd, pos, end - pos, &record);
        if (n == 0) { result = pos == start ? EMPTY : GAP; break; }
        if (n < 0) break;
        const struct fiemap_extent *e = &record;
        uint64_t next = e->fe_logical + e->fe_length;
        if (next <= pos || e->fe_logical >= end || (e->fe_flags & FIEMAP_EXTENT_DELALLOC)) break;
        if (e->fe_logical > pos) { result = GAP; break; }
        if (next >= end) { result = FULL; break; }
        pos = next;
    }
    return result;
}

static int keep_size(int fd, unsigned int b, int zero)
{
    size_t size = zero ? 2*b : 0;
    off_t offset = zero ? b : 2*b;
    off_t tail = 2*b, end = 3*b;
    /* Distinct nonzero blocks expose a partial zero on refusal as well as a
     * zero applied to the wrong side of the range on success. */
    unsigned char *expected = malloc(2*b), *observed = malloc(2*b);
    struct stat before, after;
    int rc = 2;
    if (!expected || !observed) goto out;
    memset(expected, 'A', b);
    memset(expected+b, 'B', b);
    if ((size && write(fd, expected, size) != (ssize_t)size) || fsync(fd) || fstat(fd, &before) ||
        before.st_size != (off_t)size || mapped(fd, tail, end) != EMPTY) {
        fprintf(stderr, "cannot establish fresh file and empty post-EOF range\n"); goto out;
    }
    if (size && (pread(fd, observed, size, 0) != (ssize_t)size || memcmp(observed, expected, size))) {
        fprintf(stderr, "cannot verify initial file bytes\n"); goto out;
    }
    int ret = fallocate(fd, FALLOC_FL_KEEP_SIZE | (zero ? FALLOC_FL_ZERO_RANGE : 0), offset, end-offset);
    int err = ret ? errno : 0;
    printf("%s KEEP_SIZE: offset=%lld length=%lld result=%d errno=%d\n",
           zero ? "zero" : "allocate", (long long)offset, (long long)(end-offset), ret, err);
    if (ret && err != EOPNOTSUPP) { fprintf(stderr, "unexpected fallocate error: %s\n", strerror(err)); goto out; }
    if (fsync(fd) || fstat(fd, &after)) { perror("observe after fallocate"); goto out; }
    if (after.st_size != before.st_size || (ret && after.st_blocks != before.st_blocks)) {
        fprintf(stderr, "EOF changed or refusal changed st_blocks\n"); rc = 1; goto out;
    }
    if (size) {
        if (!ret) memset(expected+b, 0, b);
        if (pread(fd, observed, size, 0) != (ssize_t)size) {
            fprintf(stderr, "incomplete read after fallocate\n"); goto out;
        }
        if (memcmp(observed, expected, size)) { fprintf(stderr, "wrong in-file bytes\n"); rc = 1; goto out; }
    }
    enum coverage cover = mapped(fd, tail, end);
    if (cover == UNOBSERVED) { fprintf(stderr, "no complete FIEMAP observation\n"); goto out; }
    rc = (ret ? cover == EMPTY : cover == FULL) ? 0 : 1;
    if (rc) fprintf(stderr, "post-EOF map contradicts fallocate result (coverage=%d)\n", cover);
    else puts(ret ? "refused: file unchanged" : "succeeded: post-EOF block mapped");
out:
    free(expected); free(observed);
    return rc;
}

static int allocate_past(int fd, unsigned int b) { return keep_size(fd, b, 0); }
static int zero_across(int fd, unsigned int b) { return keep_size(fd, b, 1); }
int main(int argc, char **argv)
{
    const pool_check checks[] = {allocate_past, zero_across};
    return run_pool_checks(argc, argv, checks, 2);
}
