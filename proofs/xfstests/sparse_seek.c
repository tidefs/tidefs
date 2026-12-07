/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#define _FILE_OFFSET_BITS 64
#include <errno.h>
#include "pool_fixture.h"

/* Start each call at a different cursor so SEEK_CUR can independently tell
 * whether a successful result was installed, or a failed seek changed it. */
static int observe(int fd, int whence, off_t start, off_t want)
{
    const off_t sentinel = 7;
    if (lseek(fd, sentinel, SEEK_SET) != sentinel) { perror("set cursor"); return 2; }
    errno = 0;
    off_t got = lseek(fd, start, whence);
    int err = errno;
    off_t cursor = lseek(fd, 0, SEEK_CUR);
    if (cursor < 0) { perror("read cursor"); return 2; }
    printf("%s at %lld: result=%lld errno=%d cursor=%lld\n",
           whence == SEEK_DATA ? "DATA" : "HOLE", (long long)start, (long long)got, err, (long long)cursor);
    if (got < 0 && err != ENXIO) return 2;
    return got == want && cursor == (want < 0 ? sentinel : want) ? 0 : 1;
}

static int sparse_seek(int fd, unsigned int block)
{
    const off_t high = (off_t)1 << 32;
    off_t eof = high + block;
    struct stat st;
    /* Only the last byte needs backing. Seeking *from* that byte avoids
     * assuming the filesystem reports the whole sparse prefix as a hole. */
    if (pwrite(fd, "X", 1, eof-1) != 1 || fsync(fd) || fstat(fd, &st) || st.st_size != eof) {
        fprintf(stderr, "cannot establish large-offset fixture\n"); return 2;
    }
    int rc = observe(fd, SEEK_DATA, eof-1, eof-1);
    if (!rc) rc = observe(fd, SEEK_HOLE, eof-1, eof);
    if (!rc) rc = observe(fd, SEEK_DATA, eof, -1);
    if (!rc) rc = observe(fd, SEEK_HOLE, eof, -1);
    if (!rc) rc = observe(fd, SEEK_HOLE, eof+1, -1);
    return rc;
}

int main(int argc, char **argv)
{
    const pool_check checks[] = {sparse_seek};
    return run_pool_checks(argc, argv, checks, 1);
}
