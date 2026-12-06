/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

/* The canonical fixture's second file contains exactly "second". Syncing an
   immutable file must leave the same descriptor readable at the same offset. */
int main(int argc, char **argv)
{
    if (argc != 3) return 2;
    int dir = open(argv[1], O_RDONLY | O_DIRECTORY);
    if (dir < 0) { perror("open fixture directory"); return 1; }
    int fd = openat(dir, argv[2], O_RDONLY | O_NONBLOCK | O_NOFOLLOW);
    if (fd < 0) { perror("openat sync fixture"); return 1; }
    if (close(dir)) return 1;
    int flags = fcntl(fd, F_GETFL);
    if (flags == -1 || !(flags & O_NONBLOCK)) { fputs("missing O_NONBLOCK on sync fixture\n", stderr); return 1; }
    char first, tail[6];
    if (read(fd, &first, 1) != 1 || first != 's') return 1;
    if (fsync(fd) != 0) { perror("fsync"); return 1; }
    if (fdatasync(fd) != 0) { perror("fdatasync"); return 1; }
    if (read(fd, tail, sizeof tail) != 5 || memcmp(tail, "econd", 5)) return 1;
    return close(fd) != 0;
}
