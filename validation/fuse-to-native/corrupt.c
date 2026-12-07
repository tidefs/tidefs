/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#define _FILE_OFFSET_BITS 64
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv)
{

    unsigned char frame[4096];
    if (argc != 3 || strlen(argv[2]) > sizeof(frame) - 65) return 2;
    const size_t size = strlen(argv[2]);
    int fd = open(argv[1], O_RDWR);
    if (fd < 0) { perror("open damage target"); return 3; }
    for (off_t off = 4096; pread(fd, frame, sizeof(frame), off) == sizeof(frame); off += 4096) {
        if (memcmp(frame, "TIDEFRM\0", 8) || memcmp(frame + 64, argv[2], size) || frame[64 + size] != '\n') continue;
        frame[64] ^= 0x80;
        if (pwrite(fd, frame + 64, 1, off + 64) != 1 || fsync(fd) || close(fd)) return 4;
        printf("M3:damaged-byte=%lld\n", (long long)off + 64);
        return 0;
    }
    return 5;
}
