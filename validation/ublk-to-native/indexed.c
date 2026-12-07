/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 3) return 2;
    int write_mode = !strcmp(argv[1], "write");
    if (!write_mode && strcmp(argv[1], "verify")) return 3;
    int fd = open(argv[2], (write_mode ? O_RDWR : O_RDONLY) | O_DIRECT | O_CLOEXEC);
    if (fd < 0) { perror("block open"); return 4; }
    unsigned char buf[4096] __attribute__((aligned(4096)));
    for (unsigned i = 0; i < 80; ++i) {
        off_t pos = 16384 * i;
        if (write_mode) {
            memset(buf, i + 1, sizeof(buf));
            if (pwrite(fd, buf, sizeof(buf), pos) != sizeof(buf)) { perror("pwrite"); return 5; }
            continue;
        }
        if (pread(fd, buf, sizeof(buf), pos) != sizeof(buf)) { perror("pread"); return 6; }
        for (size_t j = 0; j < sizeof(buf); ++j)
            if (buf[j] != i + 1) return 7;
        if (pread(fd, buf, sizeof(buf), pos + 4096) != sizeof(buf)) return 8;
        for (size_t j = 0; j < sizeof(buf); ++j)
            if (buf[j]) return 9;
    }
    if (write_mode && fsync(fd)) { perror("fsync"); return 10; }
    return close(fd) != 0;
}
