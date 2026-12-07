/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/falloc.h>
#include <string.h>
#include "fiemap_class.h"
#include "pool_fixture.h"

/* Start with hole, data, hole, unwritten, hole. Query each block rather than
 * inferring which gaps were filled from the aggregate allocation count. */
static int observe(int fd, unsigned int b, unsigned int blocks, int reserved,
                   const unsigned char *expected, unsigned char *seen)
{
    struct stat st;
    size_t size = blocks*b;
    if (fstat(fd, &st)) { perror("fstat"); return 2; }
    if (st.st_size != (off_t)size ||
        st.st_blocks != (blkcnt_t)((reserved ? blocks : 2)*b/512)) {
        fprintf(stderr, "wrong EOF or block count\n"); return 1;
    }
    if (pread(fd, seen, size, 0) != (ssize_t)size) return 2;
    if (memcmp(seen, expected, size)) { fprintf(stderr, "wrong file bytes\n"); return 1; }
    for (unsigned int i = 0; i < blocks; ++i) {
        enum block_kind want = i == 1 ? DATA : (reserved || i == 3) ? UNWRITTEN : HOLE;
        int rc = check_fiemap_class(fd, i*b, (i+1)*b, want);
        if (rc) { fprintf(stderr, "could not confirm extent class for block %u\n", i); return rc; }
    }
    return 0;
}

static int reserve(int fd, unsigned int b, int keep)
{
    unsigned int blocks = keep ? 5 : 6;
    unsigned char *expected = calloc(6, b), *seen = malloc(6*b);
    int rc = 2;
    if (!expected || !seen) goto out;
    memset(expected+b, 'B', b);
    if (ftruncate(fd, 5*b) || pwrite(fd, expected+b, b, b) != (ssize_t)b ||
        fallocate(fd, FALLOC_FL_KEEP_SIZE, 3*b, b) || fsync(fd) ||
        observe(fd, b, 5, 0, expected, seen) != 0) {
        fprintf(stderr, "mixed reservation fixture not established\n"); goto out;
    }
    int ret = fallocate(fd, keep ? FALLOC_FL_KEEP_SIZE : 0, 0, blocks*b);
    if (ret) fprintf(stderr, "reservation refused: %s\n", strerror(errno));
    rc = observe(fd, b, ret ? 5 : blocks, !ret, expected, seen);
    if (rc) goto out;
    if (ret) { rc = 2; goto out; } /* Unchanged refusal is not a successful reservation. */
    ret = fallocate(fd, keep ? FALLOC_FL_KEEP_SIZE : 0, 0, blocks*b);
    if (ret) fprintf(stderr, "repeat reservation refused: %s\n", strerror(errno));
    rc = observe(fd, b, blocks, 1, expected, seen);
    if (!rc && ret) rc = 2;
out:
    free(expected); free(seen);
    return rc;
}

static int within(int fd, unsigned int b) { return reserve(fd, b, 1); }
static int extend(int fd, unsigned int b) { return reserve(fd, b, 0); }

int main(int argc, char **argv)
{
    const pool_check checks[] = {within, extend};
    return run_pool_checks(argc, argv, checks, 2);
}
