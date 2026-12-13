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
#include <linux/aio_abi.h>
#include <sys/syscall.h>

#define CHECK(expr) do { if (!(expr)) { perror(#expr); exit(1); } } while (0)

// The owner publishes this write, but neither answer reaches the card.
// A real file barrier must finish before the block request times out.
static void silent_volume(int disk, int file, void *page) {
    aio_context_t ctx = 0;
    CHECK(syscall(SYS_io_setup, 1, &ctx) == 0);
    memset(page, 0xa6, 512);
    struct iocb write = {.aio_lio_opcode = IOCB_CMD_PWRITE, .aio_fildes = disk,
                         .aio_buf = (unsigned long)page, .aio_nbytes = 512, .aio_offset = 16384};
    struct iocb *request = &write;
    CHECK(syscall(SYS_io_submit, ctx, 1, &request) == 1);
    CHECK(fsync(file) == 0);
    struct io_event event;
    CHECK(syscall(SYS_io_getevents, ctx, 0, 1, &event, NULL) == 0);
    CHECK(syscall(SYS_io_getevents, ctx, 1, 1, &event, NULL) == 1);
    CHECK(event.res == -EIO && event.obj == (unsigned long)request);
    CHECK(syscall(SYS_io_destroy, ctx) == 0);
    CHECK(pread(disk, page, 512, 16384) == -1 && errno == EIO);
    puts("Linux: file sync completed with block write pending; write and fenced read failed");
}

int main(int argc, char **argv) {
    static unsigned char page[4096] __attribute__((aligned(4096)));
    static unsigned char result[4096] __attribute__((aligned(4096)));
    unsigned long long bytes = 0;
    CHECK(getppid() == 1 && getpid() != 1);
    int restricted = argc == 2 && !strcmp(argv[1], "restricted");
    int readback = restricted || (argc == 2 && !strcmp(argv[1], "inherited"));
    CHECK(argc == 1 || readback);
    int disk = open("/dev/vda", (readback ? O_RDONLY : O_RDWR) | O_DIRECT);
    CHECK(disk >= 0);
    int ro = -1;
    CHECK(ioctl(disk, BLKROGET, &ro) == 0 && ro == readback);
    if (restricted) {
        // Linux can defer refusal until the first write to the block device.
        int writer = open("/dev/vda", O_RDWR | O_DIRECT);
        if (writer >= 0) {
            memset(page, 0x37, sizeof page);
            CHECK(pwrite(writer, page, sizeof page, 4096) == -1);
            CHECK(errno == EROFS || errno == EACCES || errno == EPERM ||
                  errno == EIO || errno == EOPNOTSUPP);
            CHECK(close(writer) == 0);
            puts("Linux: read-only virtio-blk refused direct write");
        } else {
            CHECK(errno == EROFS || errno == EACCES || errno == EPERM);
            puts("Linux: read-only virtio-blk refused writable open");
        }
    }
    enum { original = 128 * 1024, extension = 8 * 1024 };
    CHECK(ioctl(disk, BLKGETSIZE64, &bytes) == 0);
    CHECK(bytes == (readback ? original + extension : original));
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
    CHECK(pread(disk, result, 512, original - 512) == 512 && !memcmp(page, result, 512));
    if (readback) {
        static unsigned char tail[extension] __attribute__((aligned(4096)));
        memset(tail, 0x37, sizeof tail);
        CHECK(pread(disk, tail, sizeof tail, original) == sizeof tail);
        for (unsigned i = 0; i < sizeof tail; ++i) CHECK(tail[i] == 0);
        puts("Linux: grew to 136 KiB, old last sector intact and all 16 new sectors zero");
    }
    CHECK(pread(disk, result, 512, bytes) == 0);
    if (restricted) {
        static unsigned char volume[original] __attribute__((aligned(4096)));
        static unsigned char expected[sizeof volume];
        memcpy(expected + 4096, page, sizeof page);
        memset(expected + 3584, 0x5c, 1024);
        memset(expected + 16384, 0xa6, 512);
        memset(expected + sizeof volume - 512, 0x5c, 512);
        CHECK(pread(disk, volume, sizeof volume, 0) == sizeof volume);
        CHECK(memcmp(volume, expected, sizeof volume) == 0);
        puts("Linux: full volume including unacknowledged write survived worker replacement");
    }
    if (!readback) puts("Linux: named volume write, flush, crossing and final sectors");

    const char *path = "/mnt/work/ready";
    const char *tmp = "/mnt/work/tmp";
    struct stat st;
    umask(0);
    CHECK(stat(tmp, &st) == -1 && errno == ENOENT);
    enum { length = 128 * 1024, offset = 4093, cut = 30 * 4096 + 117 };
    static unsigned char payload[length] __attribute__((aligned(4096)));
    static unsigned char actual[length] __attribute__((aligned(4096)));
    static unsigned char patch[8193];
    for (unsigned i = 0; i < length; ++i) payload[i] = 1 + (i * 17 + (i >> 8)) % 255;
    for (unsigned i = 0; i < sizeof patch; ++i) patch[i] = payload[offset + i] ^ 0xff;
    if (!readback) {
        CHECK(mkdir("/mnt/work", 0750) == 0);
        int fd = open(tmp, O_CREAT | O_EXCL | O_RDWR, 0640);
        CHECK(fd >= 0);
        CHECK(write(fd, payload, sizeof payload) == sizeof payload);
        CHECK(pread(fd, actual, length - cut, cut) == length - cut);
        CHECK(memcmp(actual, payload + cut, length - cut) == 0);
        CHECK(pwrite(fd, patch, sizeof patch, offset) == sizeof patch);
        CHECK(ftruncate(fd, cut) == 0);
        CHECK(fstat(fd, &st) == 0 && st.st_size == cut);
        CHECK(pread(fd, actual, 1, cut) == 0);
        CHECK(ftruncate(fd, length) == 0);
        silent_volume(disk, fd, page);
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
    } else {
        CHECK(open(path, O_WRONLY | O_TRUNC) == -1 && errno == EROFS);
        CHECK(open(tmp, O_CREAT | O_EXCL | O_WRONLY, 0600) == -1 && errno == EROFS);
        CHECK(unlink(path) == -1 && errno == EROFS);
        CHECK(stat(tmp, &st) == -1 && errno == ENOENT);
        printf("Linux: %s read-only filesystem refused truncate, create and unlink\n", argv[1]);
    }
    memcpy(payload + offset, patch, sizeof patch);
    memset(payload + cut, 0, length - cut);
    memset(actual, 0xa5, sizeof actual);
    CHECK(stat(path, &st) == 0 && st.st_nlink == 1 && (st.st_mode & 0777) == 0640);
    CHECK(st.st_size == sizeof payload);
    int fd = open(path, O_RDONLY);
    CHECK(fd >= 0 && read(fd, actual, sizeof actual) == sizeof actual);
    CHECK(memcmp(payload, actual, sizeof payload) == 0);
    CHECK(read(fd, actual, 1) == 0);
    CHECK(close(fd) == 0);
    CHECK(close(disk) == 0);
    puts("Linux: verified all 128 KiB including unaligned overwrite and zeroes after regrowth");
    if (readback) puts("Linux: both named datasets survived independent driver and owner replacement");
    else puts("Linux: mkdir, create, write, truncate, rename, hard link, unlink, file and directory sync");
    return 0;
}
