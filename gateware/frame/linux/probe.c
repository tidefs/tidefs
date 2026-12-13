// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Runs as PID 1's child in the diskless test guest only.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <linux/fs.h>

#define CHECK(expr) do { if (!(expr)) { perror(#expr); exit(1); } } while (0)

int main(int argc, char **argv) {
    static unsigned char page[4096] __attribute__((aligned(4096)));
    static unsigned char result[4096] __attribute__((aligned(4096)));
    unsigned long long bytes = 0;
    CHECK(getppid() == 1 && getpid() != 1);
    int readback = argc == 2 && !strcmp(argv[1], "readback");
    CHECK(argc == 1 || readback);
    int disk = open("/dev/vda", O_RDWR | O_DIRECT);
    CHECK(disk >= 0);
    CHECK(ioctl(disk, BLKGETSIZE64, &bytes) == 0 && bytes == 8192);
    for (unsigned i = 0; i < sizeof page; ++i) page[i] = i * 37 + 13;
    if (!readback) {
        CHECK(pwrite(disk, page, sizeof page, 4096) == sizeof page);
        CHECK(fsync(disk) == 0);
    }
    CHECK(pread(disk, result, sizeof result, 4096) == sizeof result);
    CHECK(memcmp(page, result, sizeof page) == 0);
    CHECK(close(disk) == 0);
    if (!readback) puts("Linux: direct block write, flush and read");
    struct stat st;
    CHECK(stat("/mnt/absent", &st) == -1 && errno == ENOENT);
    int file = open("/mnt/file", O_RDWR);
    CHECK(file >= 0);
    for (unsigned i = 0; i < sizeof page; ++i) page[i] = i * 17 + 3;
    if (!readback) {
        CHECK(pread(file, result, sizeof result, 0) == 7 && !memcmp(result, "initial", 7));
        // The local member stores one canonical payload per regular file.
        CHECK(pwrite(file, page, sizeof page, 0) == -1 && errno == EFBIG);
        CHECK(pread(file, result, sizeof result, 0) == 7 && !memcmp(result, "initial", 7));
        CHECK(pwrite(file, page, 4032, 0) == 4032);
        CHECK(fsync(file) == 0);
        CHECK(syncfs(file) == 0);
    }
    CHECK(pread(file, result, sizeof result, 0) == 4032);
    CHECK(memcmp(page, result, 4032) == 0);
    CHECK(close(file) == 0);
    if (readback) puts("Linux: block and file readback after independent driver replacement");
    else puts("Linux: ENOENT, EFBIG, 4032-byte file write, fsync, syncfs and read");
    return 0;
}
