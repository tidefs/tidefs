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
    int overwrite = !strcmp(argv[1], "overwrite");
    int fault = !strcmp(argv[1], "corrupt-write");
    int changed = !strcmp(argv[1], "verify-change");
    if (!write_mode && !overwrite && !fault && !changed && strcmp(argv[1], "verify")) return 3;
    int fd = open(argv[2], (write_mode || overwrite || fault ? O_RDWR : O_RDONLY) | O_DIRECT | O_CLOEXEC);
    if (fd < 0) { perror("block open"); return 4; }
    unsigned char buf[4096] __attribute__((aligned(4096)));
    // A prepared page crosses the boundary between two radix leaves:
    // offset 31 * 4096 spans logical chunks 31 and 32 (4032 bytes each).
    off_t cross = 31 * 4096;
    if (fault) {
        memset(buf, 0x7d, sizeof(buf));
        if (pwrite(fd, buf, sizeof(buf), cross) != -1 || errno != EIO) return 17;
        // Never allow a later flush to acknowledge a fenced writer.
        if (fsync(fd) != -1 || errno != EIO) return 18;
        return close(fd) != 0;
    }
    if (overwrite) {
        // The first chunk is present and the second is absent. A write that
        // would need a new map entry must not partially apply either chunk.
        memset(buf, 0xee, sizeof(buf));
        if (pwrite(fd, buf, sizeof(buf), 129 * 4096) != -1 || errno != EOPNOTSUPP) {
            perror("expected unsupported shape change"); return 14;
        }
        if (pread(fd, buf, sizeof(buf), 129 * 4096) != sizeof(buf)) {
            perror("read after refusal"); return 15;
        }
        for (size_t j = 0; j < sizeof(buf); ++j)
            if (buf[j] != 0) return 16;
    }
    if (write_mode || overwrite) {
        memset(buf, overwrite ? 0x7d : 0x4b, sizeof(buf));
        if (pwrite(fd, buf, sizeof(buf), cross) != sizeof(buf)) { perror("crossing pwrite"); return 11; }
    } else {
        if (pread(fd, buf, sizeof(buf), cross) != sizeof(buf)) { perror("crossing pread"); return 12; }
        for (size_t j = 0; j < sizeof(buf); ++j)
            if (buf[j] != (changed ? 0x7d : 0x4b)) return 13;
    }
    for (unsigned i = 0; !overwrite && i < 80; ++i) {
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
    if ((write_mode || overwrite) && fsync(fd)) { perror("fsync"); return 10; }
    return close(fd) != 0;
}
