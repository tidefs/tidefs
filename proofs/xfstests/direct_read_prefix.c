/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <stdlib.h>
#include <string.h>
#include "pool_fixture.h"

/* Check the cursor through a duplicate of the open file description, not
 * through a separate open. A positional read must not move this cursor. */
static int sample(int fd, int peer, off_t at, int positional, size_t request,
                  unsigned char *buf, const unsigned char *want, size_t size)
{
    off_t before = lseek(peer, 0, SEEK_CUR);
    if (before < 0 || (!positional && before != at)) return 2;
    size_t available = size - (size_t)at;
    size_t expected = request < available ? request : available;
    memset(buf, 0, request);
    ssize_t n = positional ? pread(fd, buf, request, at) : read(fd, buf, request);
    off_t after = lseek(peer, 0, SEEK_CUR);
    if (after < 0) return 2;
    if (after != before + (!positional && n > 0 ? n : 0)) {
        fprintf(stderr, "read returned %zd; shared position moved from %lld to %lld\n",
                n, (long long)before, (long long)after);
        return 1;
    }
    if (n < 0) { fprintf(stderr, "direct read refused\n"); return 2; }
    if ((size_t)n > expected || (!n && expected) || memcmp(buf, want+at, (size_t)n)) {
        fprintf(stderr, "wrong direct-read prefix at %lld (count %zd)\n", (long long)at, n);
        return 1;
    }
    for (size_t i = (size_t)n; i < request; i++) {
        if (buf[i]) { fprintf(stderr, "bytes changed past returned prefix\n"); return 1; }
    }
    /* A valid, shorter prefix doesn't establish the intended boundary. */
    return (size_t)n == expected ? 0 : 2;
}

static int prefix(int fd, unsigned int b)
{
    const size_t window = 128*1024, size = 2*window + 3*b;
    long page = sysconf(_SC_PAGESIZE);
    if (page <= 0 || window % b) return 2;
    size_t align = b > (size_t)page ? b : (size_t)page;
    unsigned char *want = malloc(size);
    void *buf = NULL;
    int peer = -1, rc = 2;
    if (!want || posix_memalign(&buf, align, size)) goto out;
    for (size_t i = 0; i < size; i++) want[i] = 1 + i%251;
    struct stat st;
    if (pwrite(fd, want, size, 0) != (ssize_t)size || fsync(fd) || fstat(fd, &st) ||
        st.st_size != (off_t)size || pread(fd, buf, size, 0) != (ssize_t)size || memcmp(buf, want, size)) {
        fprintf(stderr, "initial file not established\n"); goto out;
    }
    int flags = fcntl(fd, F_GETFL);
    if (flags < 0 || fcntl(fd, F_SETFL, flags | O_DIRECT)) {
        perror("set O_DIRECT"); goto out;
    }
    flags = fcntl(fd, F_GETFL);
    if (flags < 0 || !(flags & O_DIRECT)) goto out;
    peer = dup(fd);
    if (peer < 0 || lseek(fd, b, SEEK_SET) != (off_t)b) goto out;
    rc = sample(fd, peer, 0, 1, window+b, buf, want, size);
    if (!rc) rc = sample(peer, fd, b, 0, window+b, buf, want, size);
    if (!rc) rc = sample(fd, peer, window+2*b, 0, 2*window+b, buf, want, size);
    if (!rc) rc = sample(peer, fd, size, 0, b, buf, want, size);
out:
    if (peer >= 0 && close(peer)) rc = 2;
    free(buf); free(want);
    return rc;
}

int main(int argc, char **argv)
{
    const pool_check checks[] = {prefix};
    return run_pool_checks(argc, argv, checks, 1);
}
