// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Runs as PID 1's child in the diskless test guest only.
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <unistd.h>
#include <linux/fs.h>
#include <linux/falloc.h>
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

// Use a binary value across a page boundary. An xattr is not a string.
static const char attr[] = "user.payload";
static const char extra[] = "user.staging";
static unsigned char value[4097];
static const char link_path[] = "/mnt/work/current";
static const char source[] = "/mnt/stage/tmp";
static const char path[] = "/mnt/work/ready";

static void publish(int fd) {
    struct stat held, named;
    CHECK(fsetxattr(fd, attr, "old", 3, XATTR_CREATE) == 0);
    CHECK(fsetxattr(fd, extra, "x", 1, XATTR_CREATE) == 0);
    CHECK(fsetxattr(fd, attr, value, sizeof value, XATTR_REPLACE) == 0);
    CHECK(fsetxattr(fd, attr, "bad", 3, XATTR_CREATE) == -1 && errno == EEXIST);
    CHECK(rename(source, path) == 0);
    CHECK(fstat(fd, &held) == 0 && stat(path, &named) == 0 && held.st_ino == named.st_ino);
    CHECK(fremovexattr(fd, extra) == 0);
    CHECK(symlink("ready", link_path) == 0);
}

// Compare names as a multiset: no fixed iteration order, no duplicates.
static void listing(const char *directory, int populated) {
    DIR *dir = opendir(directory);
    CHECK(dir != NULL);
    unsigned ready = 0, current = 0;
    for (;;) {
        errno = 0;
        struct dirent *entry = readdir(dir);
        if (!entry) break;
        const char *name = entry->d_name;
        if (!strcmp(name, ".") || !strcmp(name, "..")) continue;
        if (!strcmp(name, "ready")) ++ready;
        else if (!strcmp(name, "current")) ++current;
        else {
            fprintf(stderr, "unexpected directory entry: %s/%s\n", directory, name);
            exit(1);
        }
    }
    CHECK(errno == 0 && closedir(dir) == 0);
    CHECK(ready == populated && current == populated);
}

static void check_tree(int readback) {
    struct stat file, followed;
    char target[32], names[128];
    unsigned char actual[sizeof value];
    if (readback) {
        CHECK(rename(path, source) == -1 && errno == EROFS);
        CHECK(symlink("ready", source) == -1 && errno == EROFS);
        CHECK(setxattr(path, attr, "bad", 3, XATTR_REPLACE) == -1 && errno == EROFS);
        CHECK(removexattr(path, attr) == -1 && errno == EROFS);
    }
    listing("/mnt/stage", 0);
    listing("/mnt/work", 1);
    CHECK(lstat(source, &file) == -1 && errno == ENOENT);
    CHECK(readlink(link_path, target, sizeof target) == 5 && !memcmp(target, "ready", 5));
    CHECK(stat(path, &file) == 0 && stat(link_path, &followed) == 0 && file.st_ino == followed.st_ino);
    CHECK(listxattr(path, names, sizeof names) == sizeof attr && !memcmp(names, attr, sizeof attr));
    CHECK(getxattr(path, extra, NULL, 0) == -1 && errno == ENODATA);
    CHECK(getxattr(path, attr, NULL, 0) == sizeof value);
    CHECK(getxattr(path, attr, actual, sizeof actual - 1) == -1 && errno == ERANGE);
    CHECK(getxattr(link_path, attr, actual, sizeof actual) == sizeof value);
    CHECK(!memcmp(actual, value, sizeof value));
    puts("Linux: directory listings, moved inode, relative symlink and 4097-byte user xattr verified");
}

static void sparse_file(int seed) {
    // Use the default content chunk. Allocate both boundaries and verify
    // exact bytes without transferring entire chunks through the simulator.
    enum { PAGE = 4096, CHUNK = 128 * 1024, SIZE = 3 * CHUNK };
    static const off_t data_pages[] = {
        CHUNK - 2*PAGE, CHUNK - PAGE, CHUNK, 2*CHUNK - PAGE, 2*CHUNK, 2*CHUNK + PAGE,
    };
    unsigned char data[PAGE], got[64];
    struct stat st;
    int fd = open("/mnt/sparse", seed ? O_CREAT | O_EXCL | O_RDWR : O_RDONLY, 0600);
    CHECK(fd >= 0);
    CHECK(posix_fadvise(fd, 0, 0, POSIX_FADV_RANDOM) == 0);
    if (seed) {
        CHECK(ftruncate(fd, SIZE) == 0);
        for (size_t n = 0; n < sizeof data_pages / sizeof *data_pages; n++) {
            memset(data, 0x37 + n, PAGE);
            CHECK(pwrite(fd, data, PAGE, data_pages[n]) == PAGE);
        }
        CHECK(fsync(fd) == 0);
        CHECK(lseek(fd, CHUNK - PAGE, SEEK_HOLE) > CHUNK);
        CHECK(fallocate(fd, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE,
                       CHUNK - PAGE, CHUNK + 2*PAGE) == 0);
        CHECK(fsync(fd) == 0);
        puts("Linux: committed sparse source");
        fflush(stdout);
    }
    int copy = open("/mnt/copied", seed ? O_CREAT | O_EXCL | O_RDWR : O_RDONLY, 0600);
    CHECK(copy >= 0);
    CHECK(posix_fadvise(copy, 0, 0, POSIX_FADV_RANDOM) == 0);
    if (seed) {
        off_t from = 0, to = 0;
        CHECK(syscall(SYS_copy_file_range, fd, &from, copy, &to, SIZE, 0) == SIZE);
        CHECK(from == SIZE && to == SIZE);
        puts("Linux: copy_file_range returned 384 KiB");
        fflush(stdout);
        memset(data, 0xa5, PAGE);
        CHECK(pwrite(copy, data, 1, data_pages[5]) == 1);
        CHECK(fsync(copy) == 0);
        CHECK(close(copy) == 0);
        CHECK(close(fd) == 0);
        return;
    }
    CHECK(fstat(fd, &st) == 0 && st.st_size == SIZE);
    CHECK(fstat(copy, &st) == 0 && st.st_size == SIZE);
    CHECK(lseek(fd, CHUNK - 2*PAGE, SEEK_DATA) == CHUNK - 2*PAGE);
    CHECK(lseek(fd, CHUNK - PAGE, SEEK_HOLE) == CHUNK);
    CHECK(lseek(fd, CHUNK + 17, SEEK_HOLE) == CHUNK + 17);
    CHECK(lseek(fd, CHUNK, SEEK_DATA) == 2*CHUNK);
    CHECK(lseek(fd, SIZE, SEEK_DATA) == -1 && errno == ENXIO);
    CHECK(lseek(copy, CHUNK - PAGE, SEEK_HOLE) == CHUNK);
    CHECK(lseek(copy, CHUNK + 17, SEEK_HOLE) == CHUNK + 17);
    CHECK(lseek(copy, CHUNK, SEEK_DATA) == 2*CHUNK);
    for (size_t n = 0; n < sizeof data_pages / sizeof *data_pages; n++) {
        memset(data, n == 0 || n == 5 ? 0x37 + n : 0, PAGE);
        CHECK(pread(fd, got, sizeof got, data_pages[n]) == sizeof got && !memcmp(data, got, sizeof got));
        if (n == 5) data[0] = 0xa5;
        CHECK(pread(copy, got, sizeof got, data_pages[n]) == sizeof got && !memcmp(data, got, sizeof got));
    }
    CHECK(close(copy) == 0);
    CHECK(close(fd) == 0);
}

static ino_t file_identity(int fd, char expected) {
    struct stat st;
    char byte;
    CHECK(fstat(fd, &st) == 0 && st.st_size == 1);
    CHECK(pread(fd, &byte, 1, 0) == 1 && byte == expected);
    return st.st_ino;
}

static void flagged_rename(int seed) {
    int left = open("/mnt", O_RDONLY | O_DIRECTORY);
    CHECK(left >= 0);
    if (seed) CHECK(mkdirat(left, "right", 0700) == 0);
    int right = openat(left, "right", O_RDONLY | O_DIRECTORY);
    CHECK(right >= 0);
    if (seed) {
        int a = openat(left, "first", O_CREAT | O_EXCL | O_RDWR, 0600);
        int b = openat(right, "second", O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(a >= 0 && b >= 0);
        CHECK(write(a, "A", 1) == 1 && write(b, "B", 1) == 1);
        CHECK(fsync(a) == 0 && fsync(b) == 0);
        ino_t a_id = file_identity(a, 'A'), b_id = file_identity(b, 'B');
        CHECK(a_id != b_id);
        CHECK(syscall(SYS_renameat2, left, "first", right, "second", RENAME_NOREPLACE) == -1
              && errno == EEXIST);
        struct stat st;
        CHECK(fstatat(left, "first", &st, 0) == 0 && st.st_ino == a_id);
        CHECK(fstatat(right, "second", &st, 0) == 0 && st.st_ino == b_id);
        CHECK(syscall(SYS_renameat2, left, "first", right, "second", RENAME_EXCHANGE) == 0);
        CHECK(fstatat(left, "first", &st, 0) == 0 && st.st_ino == b_id);
        CHECK(fstatat(right, "second", &st, 0) == 0 && st.st_ino == a_id);
        CHECK(file_identity(a, 'A') == a_id && file_identity(b, 'B') == b_id);
        CHECK(fsync(left) == 0 && fsync(right) == 0);
        CHECK(close(a) == 0 && close(b) == 0);
    } else {
        int a = openat(left, "first", O_RDONLY);
        int b = openat(right, "second", O_RDONLY);
        CHECK(a >= 0 && b >= 0);
        CHECK(file_identity(a, 'B') != file_identity(b, 'A'));
        CHECK(close(a) == 0 && close(b) == 0);
    }
    CHECK(close(left) == 0 && close(right) == 0);
}

static void file_allocation(int seed) {
    enum { PAGE = 4096, SPAN = 64, FIRST = 15, LAST = 49 };
    struct stat st;
    unsigned char data[SPAN], got[SPAN];
    int flags = seed ? O_CREAT | O_EXCL | O_RDWR : O_RDONLY;
    int reserve = open("/mnt/reserved", flags, 0600);
    CHECK(reserve >= 0);
    if (seed) {
        CHECK(fstat(reserve, &st) == 0 && st.st_size == 0 && st.st_blocks == 0);
        CHECK(fallocate(reserve, FALLOC_FL_KEEP_SIZE, 2 * PAGE, PAGE) == 0);
        CHECK(fsync(reserve) == 0);
    }
    CHECK(fstat(reserve, &st) == 0 && st.st_size == 0 && st.st_blocks == PAGE / 512);
    CHECK(pread(reserve, got, sizeof got, 2 * PAGE) == 0);
    CHECK(close(reserve) == 0);

    int zero = open("/mnt/zero-range", flags, 0600);
    CHECK(zero >= 0);
    memset(data, 0x7d, sizeof data);
    if (seed) {
        CHECK(write(zero, data, sizeof data) == sizeof data);
        CHECK(fsync(zero) == 0);
        CHECK(fallocate(zero, FALLOC_FL_ZERO_RANGE, FIRST, LAST - FIRST) == 0);
        CHECK(fsync(zero) == 0);
    }
    memset(data + FIRST, 0, LAST - FIRST);
    CHECK(fstat(zero, &st) == 0 && st.st_size == SPAN);
    CHECK(pread(zero, got, sizeof got, 0) == sizeof got && !memcmp(data, got, sizeof data));
    CHECK(close(zero) == 0);
}

static unsigned char block_space_byte(unsigned block, unsigned offset) {
    return 0xa6 ^ (offset & 1 ? block >> 8 : block);
}

static void block_space(int seed) {
    enum { PAGE = 4096, REQUEST = PAGE, TARGET = 2,
           RESERVE = 1 << 20, GROWTH = 512 << 10 };
    static unsigned char data[REQUEST] __attribute__((aligned(PAGE)));
    static const char reserve[] = "/mnt/space-reservation";
    int disk = open("/dev/vda", (seed ? O_RDWR : O_RDONLY) | O_DIRECT);
    CHECK(disk >= 0);
    if (seed) {
        int file = open(reserve, O_RDWR);
        CHECK(file >= 0);
        struct stat st;
        CHECK(fstat(file, &st) == 0 && st.st_blocks == RESERVE / 512);
        for (unsigned p = 0; p < TARGET; ++p) {
            for (unsigned i = 0; i < REQUEST; ++i)
                data[i] = block_space_byte(p, i);
            CHECK(pwrite(disk, data, REQUEST, p * REQUEST) == REQUEST);
        }
        CHECK(fsync(disk) == 0);
        // Establish pressure through virtio-fs after mapping the block target.
        CHECK(fallocate(file, 0, RESERVE, GROWTH) == 0 && fsync(file) == 0);
        CHECK(fstat(file, &st) == 0 && st.st_blocks == (RESERVE + GROWTH) / 512);
        memset(data, 0x5c, REQUEST);
        CHECK(pwrite(disk, data, REQUEST, TARGET * REQUEST) == -1 && errno == EIO);
        puts("Linux: refused the new block write after growing the file reservation");
        CHECK(pread(disk, data, REQUEST, TARGET * REQUEST) == REQUEST);
        for (unsigned i = 0; i < REQUEST; ++i) CHECK(data[i] == 0);
        uint64_t span[2] = {0, TARGET * REQUEST};
        fputs("Linux: request write-zeroes over two mapped blocks under pressure\n", stderr);
        CHECK(ioctl(disk, BLKZEROOUT, span) == -1 && errno == EIO);
        fputs("Linux: verify the device still reads and syncs after the zeroout refusal\n", stderr);
        for (unsigned p = 0; p < TARGET; ++p) {
            CHECK(pread(disk, data, REQUEST, p * REQUEST) == REQUEST);
            for (unsigned i = 0; i < REQUEST; ++i) CHECK(data[i] == block_space_byte(p, i));
        }
        CHECK(fsync(disk) == 0);
        CHECK(close(file) == 0 && unlink(reserve) == 0);
        int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 0 && fsync(dir) == 0 && close(dir) == 0);
        memset(data, 0x5c, REQUEST);
        CHECK(pwrite(disk, data, REQUEST, TARGET * REQUEST) == REQUEST && fsync(disk) == 0);
    } else {
        CHECK(access(reserve, F_OK) == -1 && errno == ENOENT);
    }
    for (unsigned p = 0; p <= TARGET; ++p) {
        CHECK(pread(disk, data, REQUEST, p * REQUEST) == REQUEST);
        for (unsigned i = 0; i < REQUEST; ++i)
            CHECK(data[i] == (p == TARGET ? 0x5c : block_space_byte(p, i)));
    }
    CHECK(close(disk) == 0);
}

static void publish_tmpfile(int seed) {
    static const char name[] = "published";
    unsigned char expected[4096], observed[sizeof expected];
    for (unsigned i = 0; i < sizeof expected; ++i)
        expected[i] = i * 31 + (i >> 8);
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    CHECK(dir >= 0);
    struct stat st, fd_st;
    if (seed) {
        int fd = openat(dir, ".", O_TMPFILE | O_RDWR, 0600);
        CHECK(fd >= 0);
        CHECK(fstat(fd, &fd_st) == 0 && fd_st.st_nlink == 0);
        CHECK(write(fd, expected, sizeof expected) == sizeof expected && fsync(fd) == 0);
        CHECK(fstatat(dir, name, &st, 0) == -1 && errno == ENOENT);
        CHECK(linkat(fd, "", dir, name, AT_EMPTY_PATH) == 0);
        CHECK(fstatat(dir, name, &st, 0) == 0 && st.st_ino == fd_st.st_ino && st.st_nlink == 1);
        CHECK(fsync(dir) == 0 && close(fd) == 0);
    }
    int fd = openat(dir, name, O_RDONLY);
    CHECK(fd >= 0);
    CHECK(fstat(fd, &st) == 0 && st.st_nlink == 1 && st.st_size == sizeof expected);
    CHECK(read(fd, observed, sizeof observed) == sizeof observed && !memcmp(observed, expected, sizeof expected));
    CHECK(close(fd) == 0 && close(dir) == 0);
}

static void shared_mapping(int seed) {
    enum { PAGE = 4096, SPAN = 3 * PAGE, EOF_AFTER_TRUNCATE = 2 * PAGE + 31 };
    static const char name[] = "/mnt/shared-mapping";
    static unsigned char expected[SPAN], actual[SPAN];
    struct stat status;
    memset(expected, 0x34, sizeof expected);
    if (seed) {
        int fd = open(name, O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(fd >= 0 && write(fd, expected, sizeof expected) == sizeof expected);
        CHECK(fsync(fd) == 0 && close(fd) == 0);
        fd = open(name, O_RDWR | O_APPEND);
        CHECK(fd >= 0);
        unsigned char *map = mmap(NULL, SPAN, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0);
        CHECK(map != MAP_FAILED && !memcmp(map, expected, SPAN));
        memset(map + PAGE - 11, 0x9c, 37);
        CHECK(msync(map, 2 * PAGE, MS_SYNC) == 0 && fsync(fd) == 0);
        CHECK(fstat(fd, &status) == 0);
        if (status.st_size != SPAN) {
            fprintf(stderr, "mapped write grew file: expected %d bytes, got %lld\n",
                    SPAN, (long long)status.st_size);
            exit(1);
        }
        CHECK(write(fd, "a", 1) == 1 && fsync(fd) == 0);
        CHECK(pread(fd, actual, 1, SPAN) == 1 && actual[0] == 'a');
        CHECK(ftruncate(fd, EOF_AFTER_TRUNCATE) == 0);
        CHECK(ftruncate(fd, SPAN) == 0);
        CHECK(map[EOF_AFTER_TRUNCATE] == 0 && map[SPAN - 1] == 0);
        map[SPAN - 2] = 0x5d;
        CHECK(msync(map + 2 * PAGE, PAGE, MS_SYNC) == 0 && fsync(fd) == 0);
        CHECK(munmap(map, SPAN) == 0 && close(fd) == 0);
    }
    memset(expected + PAGE - 11, 0x9c, 37);
    memset(expected + EOF_AFTER_TRUNCATE, 0, SPAN - EOF_AFTER_TRUNCATE);
    expected[SPAN - 2] = 0x5d;
    int fd = open(name, O_RDONLY);
    CHECK(fd >= 0 && fstat(fd, &status) == 0 && status.st_size == SPAN);
    CHECK(pread(fd, actual, sizeof actual, 0) == sizeof actual && !memcmp(actual, expected, SPAN));
    CHECK(pread(fd, actual, 1, SPAN) == 0 && close(fd) == 0);
    puts("PASSED Linux shared mapping preserved offsets, length and truncated tail");
}

static void set_status(int fd, int set, int clear) {
    int flags = fcntl(fd, F_GETFL);
    CHECK(flags >= 0 && fcntl(fd, F_SETFL, (flags | set) & ~clear) == 0);
    flags = fcntl(fd, F_GETFL);
    CHECK(flags >= 0 && (flags & set) == set && !(flags & clear));
}

static void descriptor_status(int seed) {
    enum { PAGE = 4096, SPAN = 2 * PAGE };
    static const char name[] = "/mnt/descriptor-status";
    static unsigned char page[PAGE] __attribute__((aligned(PAGE)));
    static unsigned char expected[SPAN + 1], actual[SPAN + 2];
    memset(expected, 'A', sizeof expected);
    if (seed) {
        int fd = open(name, O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(fd >= 0 && write(fd, expected, SPAN) == SPAN);
        CHECK(fsync(fd) == 0 && close(fd) == 0);
        fd = open(name, O_RDWR | O_APPEND);
        CHECK(fd >= 0);
        set_status(fd, 0, O_APPEND);
        CHECK(pwrite(fd, "B", 1, 1) == 1 && fsync(fd) == 0);
        CHECK(pread(fd, actual, 2, 0) == 2 && !memcmp(actual, "AB", 2));
        CHECK(pread(fd, actual, 1, SPAN) == 0);
        set_status(fd, O_APPEND, 0);
        CHECK(pwrite(fd, "Z", 1, 1) == 1 && fsync(fd) == 0);
        CHECK(pread(fd, actual, 2, 0) == 2 && !memcmp(actual, "AB", 2));
        CHECK(pread(fd, actual, 2, SPAN) == 1 && actual[0] == 'Z');
        CHECK(close(fd) == 0);

        fd = open(name, O_RDWR | O_DIRECT);
        CHECK(fd >= 0);
        memset(page, 'C', sizeof page);
        CHECK(pwrite(fd, page, PAGE, 1) == -1 && errno == EINVAL);
        set_status(fd, 0, O_DIRECT);
        CHECK(pwrite(fd, page, PAGE, 1) == PAGE && fsync(fd) == 0);
        CHECK(pread(fd, page, PAGE, 1) == PAGE && page[0] == 'C' && page[PAGE-1] == 'C');
        set_status(fd, O_DIRECT, 0);
        memset(page, 'D', sizeof page);
        CHECK(pread(fd, page, PAGE, 1) == -1 && errno == EINVAL && page[0] == 'D');
        CHECK(pwrite(fd, page, PAGE, 1) == -1 && errno == EINVAL);
        CHECK(pread(fd, page, PAGE, 0) == PAGE && page[0] == 'A' && page[PAGE-1] == 'C');
        CHECK(close(fd) == 0);
    }
    memset(expected + 1, 'C', PAGE);
    expected[SPAN] = 'Z';
    int fd = open(name, O_RDONLY);
    CHECK(fd >= 0 && pread(fd, actual, sizeof actual, 0) == sizeof expected);
    CHECK(!memcmp(actual, expected, sizeof expected) && close(fd) == 0);
    puts("PASSED Linux live append and direct flags preserved exact file bytes");
}

static void file_sync_loss(int recover) {
    static const char expected[] = "file sync reached the Pool";
    int fd = open("/mnt/ambiguous-sync", recover ? O_RDONLY : O_CREAT | O_EXCL | O_RDWR, 0600);
    CHECK(fd >= 0);
    if (recover) {
        char got[sizeof expected];
        CHECK(read(fd, got, sizeof got) == sizeof got && !memcmp(got, expected, sizeof got));
        CHECK(close(fd) == 0);
        return;
    }
    CHECK(write(fd, expected, sizeof expected) == sizeof expected);
    puts("Linux: waiting for the result of the file sync");
    fflush(stdout);
    CHECK(fsync(fd) == -1 && errno == EIO);
    CHECK(close(fd) == 0 || errno == EIO);
    CHECK(open("/mnt/new-after-fence", O_RDONLY) == -1 && errno == EIO);
}

enum { QUORUM_FILE_MAX = 4032 };

static void check_file_bytes(int fd, const unsigned char *expected, size_t size) {
    unsigned char got[QUORUM_FILE_MAX + 1];
    struct stat status;
    CHECK(fstat(fd, &status) == 0 && status.st_size == (off_t)size);
    CHECK(pread(fd, got, sizeof got, 0) == (ssize_t)size && memcmp(got, expected, size) == 0);
    CHECK(pread(fd, got, 1, size) == 0);
}

static void quorum_file_resize(int remounted, int cold) {
    static const char seed[] = "canonical filesystem seed contents";
    unsigned char expected[QUORUM_FILE_MAX] = {0};
    int fd = open("/mnt/source", cold ? O_RDONLY : O_RDWR);
    CHECK(fd >= 0);
    if (!cold && !remounted) {
        for (size_t i = 0; i < 13; i++)
            memcpy(expected + i * (sizeof seed - 1), seed, sizeof seed - 1);
        check_file_bytes(fd, expected, 13 * (sizeof seed - 1));
        CHECK(ftruncate(fd, QUORUM_FILE_MAX - 1) == 0);
        check_file_bytes(fd, expected, QUORUM_FILE_MAX - 1);
        CHECK(pwrite(fd, "x", 1, QUORUM_FILE_MAX - 1) == 1);
        expected[QUORUM_FILE_MAX - 1] = 'x';
        CHECK(pwrite(fd, "no", 2, QUORUM_FILE_MAX - 1) == -1 && errno == EFBIG);
        CHECK(ftruncate(fd, QUORUM_FILE_MAX + 1) == -1 && errno == EFBIG);
        check_file_bytes(fd, expected, QUORUM_FILE_MAX);
        CHECK(ftruncate(fd, 64) == 0);
        check_file_bytes(fd, expected, 64);
        CHECK(fsync(fd) == 0 && close(fd) == 0);
        return;
    }
    if (remounted) {
        memcpy(expected, seed, sizeof seed - 1);
        memcpy(expected + sizeof seed - 1, seed, 64 - (sizeof seed - 1));
        check_file_bytes(fd, expected, 64);
        CHECK(close(fd) == 0);
        fd = open("/mnt/source", O_RDWR | O_TRUNC);
        CHECK(fd >= 0);
        check_file_bytes(fd, expected, 0);
        memset(expected, 0, sizeof expected);
        CHECK(pwrite(fd, "z", 1, QUORUM_FILE_MAX - 1) == 1);
        CHECK(fsync(fd) == 0);
    }
    expected[QUORUM_FILE_MAX - 1] = 'z';
    check_file_bytes(fd, expected, QUORUM_FILE_MAX);
    CHECK(close(fd) == 0);
}

static void quorum_ext4(int seed, int dirty) {
    enum { PAGE = 4096, IMAGE = 8 * 1024 * 1024, SUPER = 1024 };
    static unsigned char page[PAGE] __attribute__((aligned(PAGE)));
    int disk = open("/dev/vda", (seed ? O_WRONLY : O_RDONLY) | O_DIRECT);
    CHECK(disk >= 0);
    if (seed) {
        int image = open("/quorum.ext4", O_RDONLY);
        struct stat st;
        CHECK(image >= 0 && fstat(image, &st) == 0 && st.st_size == IMAGE);
        // The two quorum holders are the first writers of a fresh thin volume.
        for (off_t at = 0; at < IMAGE; at += PAGE) {
            CHECK(pread(image, page, PAGE, at) == PAGE);
            size_t n = 0;
            while (n < PAGE && !page[n]) n++;
            if (n != PAGE) CHECK(pwrite(disk, page, PAGE, at) == PAGE);
        }
        CHECK(close(image) == 0 && fsync(disk) == 0);
    } else {
        CHECK(pread(disk, page, PAGE, 0) == PAGE);
        // Check the on-disk recovery bit without mounting ext4.
        CHECK(page[SUPER + 56] == 0x53 && page[SUPER + 57] == 0xef);
        CHECK((page[SUPER + 92] & 4) && !!(page[SUPER + 96] & 4) == dirty);
    }
    CHECK(close(disk) == 0);
}

int main(int argc, char **argv) {
    if (argc == 2 && (!strcmp(argv[1], "seed-quorum-ext4") || !strcmp(argv[1], "check-clean-ext4") ||
                      !strcmp(argv[1], "check-dirty-ext4"))) {
        quorum_ext4(!strcmp(argv[1], "seed-quorum-ext4"), !strcmp(argv[1], "check-dirty-ext4"));
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "block-space-refusal") || !strcmp(argv[1], "block-space-read"))) {
        block_space(!strcmp(argv[1], "block-space-refusal"));
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "tmpfile-seed") || !strcmp(argv[1], "tmpfile-read"))) {
        publish_tmpfile(!strcmp(argv[1], "tmpfile-seed"));
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "mmap-seed") || !strcmp(argv[1], "mmap-read"))) {
        shared_mapping(!strcmp(argv[1], "mmap-seed"));
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "flags-seed") || !strcmp(argv[1], "flags-read"))) {
        descriptor_status(!strcmp(argv[1], "flags-seed"));
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "quorum-resize") || !strcmp(argv[1], "quorum-remount") ||
                      !strcmp(argv[1], "quorum-resize-read"))) {
        quorum_file_resize(!strcmp(argv[1], "quorum-remount"), !strcmp(argv[1], "quorum-resize-read"));
        return 0;
    }
    if (argc == 2 && !strcmp(argv[1], "quorum-lost-edit")) {
        static const char patch[] = "persisted by the LiteX card";
        int fd = open("/mnt/source", O_RDWR);
        CHECK(fd >= 0);
        CHECK(pwrite(fd, patch, sizeof patch - 1, 0) == -1 && errno == EIO);
        CHECK(close(fd) == 0 || errno == EIO);
        puts("Linux: quorum edit returned EIO");
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "file-sync-loss") || !strcmp(argv[1], "file-sync-recover"))) {
        file_sync_loss(!strcmp(argv[1], "file-sync-recover"));
        return 0;
    }
    if (argc == 2 && !strcmp(argv[1], "quorum-block-loss")) {
        unsigned char bytes[4096] __attribute__((aligned(4096)));
        int disk = open("/dev/vda", O_RDWR | O_DIRECT);
        CHECK(disk >= 0);
        memset(bytes, 0xa6, sizeof bytes);
        CHECK(pwrite(disk, bytes, sizeof bytes, 16384) == -1 && errno == EIO);
        CHECK(close(disk) == 0);
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "bridge-loss") || !strcmp(argv[1], "bridge-recover"))) {
        enum { SECTOR = 512, AT = 16384 };
        unsigned char bytes[SECTOR] __attribute__((aligned(4096)));
        int recovering = !strcmp(argv[1], "bridge-recover");
        int disk = open("/dev/vda", (recovering ? O_RDONLY : O_RDWR) | O_DIRECT);
        CHECK(disk >= 0);
        memset(bytes, 0xa6, sizeof bytes);
        if (recovering) {
            memset(bytes, 0, sizeof bytes);
            CHECK(pread(disk, bytes, sizeof bytes, AT) == sizeof bytes);
            for (size_t i = 0; i < sizeof bytes; i++) CHECK(bytes[i] == 0xa6);
        } else {
            CHECK(pwrite(disk, bytes, sizeof bytes, AT) == -1 && errno == EIO);
            CHECK(pread(disk, bytes, sizeof bytes, 4096) == -1 && errno == EIO);
        }
        CHECK(close(disk) == 0);
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "sparse-seed") || !strcmp(argv[1], "sparse-read"))) {
        sparse_file(!strcmp(argv[1], "sparse-seed"));
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "rename-seed") || !strcmp(argv[1], "rename-read"))) {
        flagged_rename(!strcmp(argv[1], "rename-seed"));
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "allocation-seed") || !strcmp(argv[1], "allocation-read"))) {
        file_allocation(!strcmp(argv[1], "allocation-seed"));
        return 0;
    }
    if (argc == 2 && !strcmp(argv[1], "discard")) {
        int disk = open("/dev/vda", O_RDWR);
        uint64_t span[2] = { 15 * 4096, 4096 };
        CHECK(disk >= 0 && ioctl(disk, BLKDISCARD, span) == 0);
        CHECK(fsync(disk) == 0 && close(disk) == 0);
        return 0;
    }
    if (argc == 2 && (!strcmp(argv[1], "zero-preserve") || !strcmp(argv[1], "zero-unmap"))) {
        int disk = open("/dev/vda", O_RDWR);
        uint64_t span[2] = { 15 * 4096, 512 };
        CHECK(disk >= 0);
        if (!strcmp(argv[1], "zero-preserve"))
            CHECK(ioctl(disk, BLKZEROOUT, span) == 0);
        else
            CHECK(fallocate(disk, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, span[0], 4096) == 0);
        CHECK(fsync(disk) == 0 && close(disk) == 0);
        return 0;
    }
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

    for (unsigned i = 0; i < sizeof value; ++i) value[i] = i * 31 + (i >> 8);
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
        CHECK(mkdir("/mnt/stage", 0750) == 0);
        int fd = open(source, O_CREAT | O_EXCL | O_RDWR, 0640);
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
        publish(fd);
        CHECK(close(fd) == 0);
        CHECK(link(path, tmp) == 0);
        CHECK(stat(tmp, &st) == 0 && st.st_nlink == 2);
        CHECK(unlink(tmp) == 0);
        // Drop the last name of a separate inode. The hard link above
        // leaves its inode live, so it need not issue a priority FORGET.
        fd = open(tmp, O_CREAT | O_EXCL | O_RDWR, 0600);
        CHECK(fd >= 0 && close(fd) == 0 && unlink(tmp) == 0);
        int dir = open("/mnt/stage", O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 0 && fsync(dir) == 0 && close(dir) == 0);
        dir = open("/mnt/work", O_RDONLY | O_DIRECTORY);
        CHECK(dir >= 0 && fsync(dir) == 0 && syncfs(dir) == 0 && close(dir) == 0);
    } else {
        CHECK(open(path, O_WRONLY | O_TRUNC) == -1 && errno == EROFS);
        CHECK(open(tmp, O_CREAT | O_EXCL | O_WRONLY, 0600) == -1 && errno == EROFS);
        CHECK(unlink(path) == -1 && errno == EROFS);
        CHECK(stat(tmp, &st) == -1 && errno == ENOENT);
        printf("Linux: %s read-only filesystem refused truncate, create and unlink\n", argv[1]);
    }
    check_tree(readback);
    memcpy(payload + offset, patch, sizeof patch);
    memset(payload + cut, 0, length - cut);
    memset(actual, 0xa5, sizeof actual);
    CHECK(stat(path, &st) == 0 && st.st_nlink == 1 && (st.st_mode & 0777) == 0640);
    CHECK(st.st_size == sizeof payload);
    int fd = open(link_path, O_RDONLY);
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
