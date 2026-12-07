/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#define _FILE_OFFSET_BITS 64
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    int fd = open(argv[1], O_RDWR);
    if (fd < 0) return 3;
    unsigned char frame[4096], pattern[64];
    memset(pattern, 80, sizeof(pattern));
    off_t size = lseek(fd, 0, SEEK_END);
    for (off_t off = size - sizeof(frame); off >= 4096; off -= sizeof(frame)) {
        if (pread(fd, frame, sizeof(frame), off) != sizeof(frame)) return 4;
        if (memcmp(frame, "TIDEFRM\0", 8)) continue;
        for (size_t j = 64; j + sizeof(pattern) <= sizeof(frame); ++j) {
            if (memcmp(frame + j, pattern, sizeof(pattern))) continue;
            frame[j] ^= 0x80;
            if (pwrite(fd, frame + j, 1, off + (off_t)j) != 1 || fsync(fd) || close(fd)) return 5;
            printf("M3B:damaged-byte=%lld\n", (long long)(off + (off_t)j));
            return 0;
        }
    }
    return 6;
}
