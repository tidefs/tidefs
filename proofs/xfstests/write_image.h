/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_XFSTESTS_WRITE_IMAGE_H
#define TIDEFS_XFSTESTS_WRITE_IMAGE_H
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

/* request may be rounded up for direct I/O. Only size bytes should exist.
 * Do not mistake a previous read into the same scratch buffer for this one. */
static int check_write_image(int fd, const unsigned char *want, unsigned char *seen,
                             size_t size, size_t request)
{
    struct stat st;
    if (fstat(fd, &st)) { perror("fstat"); return 2; }
    if (st.st_size != (off_t)size) { fprintf(stderr, "wrong EOF: %lld, expected %zu\n", (long long)st.st_size, size); return 1; }
    for (size_t i = 0; i < size; i++) seen[i] = (unsigned char)~want[i];
    ssize_t n = pread(fd, seen, request, 0);
    if (n < 0) { perror("pread"); return 2; }
    if (!n && size) { fprintf(stderr, "unexpected EOF reading a nonempty file\n"); return 1; }
    if ((size_t)n > size) { fprintf(stderr, "read returned bytes beyond expected EOF\n"); return 1; }
    if (memcmp(seen, want, (size_t)n)) { fprintf(stderr, "wrong file bytes\n"); return 1; }
    if ((size_t)n < size) { fprintf(stderr, "short image read: %zd/%zu\n", n, size); return 2; }
    return 0;
}
#endif
