/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

/* The independent fixture has a NUL at offset 4 and 4032 bytes in all. */
static int expect(int fd, off_t start, int whence, off_t want)
{
    off_t got = lseek(fd, start, whence);
    int error = errno;
    if (got == want && (got != -1 || error == ENXIO)) return 1;
    fprintf(stderr, "lseek(%lld, %d): got %lld, errno %d, expected %lld\n",
            (long long)start, whence, (long long)got, got == -1 ? error : 0, (long long)want);
    return 0;
}

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    int fd = open(argv[1], O_RDONLY);
    if (fd < 0) { perror("open seek fixture"); return 1; }
    unsigned char at[2];
    int ok = expect(fd, 4, SEEK_DATA, 4) && read(fd, at, sizeof at) == 2 &&
             at[0] == 0 && at[1] == '0' && expect(fd, 4031, SEEK_HOLE, 4032) &&
             read(fd, at, 1) == 0 && expect(fd, 4032, SEEK_DATA, -1) &&
             expect(fd, 4033, SEEK_HOLE, -1);
    return close(fd) == 0 && ok ? 0 : 1;
}
