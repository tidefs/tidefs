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
    CHECK(ioctl(disk, BLKGETSIZE64, &bytes) == 0 && bytes == 128 * 1024);
    for (unsigned i = 0; i < sizeof page; ++i) page[i] = i * 37 + 13;
    if (!readback) {
        CHECK(pwrite(disk, page, sizeof page, 4096) == sizeof page);
        CHECK(fsync(disk) == 0);
        CHECK(pread(disk, result, sizeof result, 4096) == sizeof result);
        CHECK(memcmp(page, result, sizeof page) == 0);
        // Sectors 7 and 8 straddle two Pool blocks. Neither untouched end
        // may change, even after a new import and a new Linux driver.
        memset(result, 0x5c, 1024);
        CHECK(pwrite(disk, result, 1024, 3584) == 1024);
        CHECK(pwrite(disk, result, 512, bytes - 512) == 512);
        CHECK(fsync(disk) == 0);
    }
    memset(page, 0x5c, 512);
    CHECK(pread(disk, result, sizeof result, 4096) == sizeof result);
    CHECK(memcmp(page, result, sizeof page) == 0);
    CHECK(pread(disk, result, 512, bytes - 512) == 512 && !memcmp(page, result, 512));
    CHECK(pread(disk, result, 512, bytes) == 0);
    CHECK(close(disk) == 0);
    if (!readback) puts("Linux: named volume write, flush, crossing and final sectors");

    const char *path = "/mnt/work/ready";
    const char *tmp = "/mnt/work/tmp";
    struct stat st;
    umask(0);
    CHECK(stat(tmp, &st) == -1 && errno == ENOENT);
    static unsigned char payload[8193];
    static unsigned char actual[sizeof payload];
    for (unsigned i = 0; i < sizeof payload; ++i) payload[i] = i * 17 + (i >> 8) + 3;
    if (!readback) {
        CHECK(mkdir("/mnt/work", 0750) == 0);
        int fd = open(tmp, O_CREAT | O_EXCL | O_RDWR, 0640);
        CHECK(fd >= 0);
        CHECK(write(fd, payload, sizeof payload) == sizeof payload);
        CHECK(fsync(fd) == 0);
        CHECK(rename(tmp, path) == 0);
        CHECK(close(fd) == 0);
        CHECK(link(path, tmp) == 0);
        CHECK(stat(tmp, &st) == 0 && st.st_nlink == 2);
        CHECK(unlink(tmp) == 0);
        // Drop the last name of a separate inode. The hard link above
        // leaves its inode live, so it need not issue a priority FORGET.
        fd = open(tmp, O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(fd >= 0 && close(fd) == 0 && unlink(tmp) == 0);
        int dir = open("/mnt/work", O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 0 && fsync(dir) == 0 && syncfs(dir) == 0 && close(dir) == 0);
    }
    CHECK(stat(path, &st) == 0 && st.st_nlink == 1 && (st.st_mode & 0777) == 0640);
    CHECK(st.st_size == sizeof payload);
    int fd = open(path, O_RDONLY);
    CHECK(fd >= 0 && read(fd, actual, sizeof actual) == sizeof actual);
    CHECK(memcmp(payload, actual, sizeof payload) == 0);
    CHECK(close(fd) == 0);
    if (readback) puts("Linux: both named datasets survived independent driver and owner replacement");
    else puts("Linux: mkdir, create, 8193-byte write, rename, hard link, unlink, file and directory sync");
    return 0;
}
