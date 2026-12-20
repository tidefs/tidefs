/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "growth:%d: %s: %s\n", \
        __LINE__, #x, strerror(errno)); exit(1); } } while (0)

static const char prefix[] = "tidefs-growth-base\n";
static const char suffix[] = "tidefs-growth-second\n";

static void check_file(int fd, int state)
{
    const size_t a = sizeof(prefix) - 1, b = sizeof(suffix) - 1;
    struct stat attr;
    char actual[sizeof(prefix) + sizeof(suffix)];
    const size_t length = state == 0 ? 0 : a + (state == 2 ? b : 0);

    CHECK(fstat(fd, &attr) == 0);
    CHECK(S_ISREG(attr.st_mode) && attr.st_nlink == 1 && (attr.st_mode & 0777) == 0644);
    CHECK(attr.st_size == (off_t)length);
    CHECK(pread(fd, actual, sizeof(actual), 0) == (ssize_t)length);
    if (state > 0)
        CHECK(memcmp(actual, prefix, a) == 0);
    if (state == 2)
        CHECK(memcmp(actual + a, suffix, b) == 0);
    CHECK(pread(fd, actual, sizeof(actual), (off_t)length) == 0);
}

enum { grain = 131072, before_cut = 3 * grain - 17, append_len = 4096 };

static void pattern(char *out, size_t at, size_t len)
{
    for (size_t i = 0; i < len; ++i)
        out[i] = (char)((at + i) ^ ((at + i) >> 11));
}

static void check_large(int fd, off_t length)
{
    char expected[4096], actual[4096];
    struct stat attr;
    CHECK(fstat(fd, &attr) == 0 && attr.st_size == length);
    CHECK(attr.st_blocks == (length + 511) / 512);
    for (off_t pos = 0; pos < length;) {
        const size_t n = length - pos > (off_t)sizeof(actual) ? sizeof(actual) : (size_t)(length - pos);
        pattern(expected, (size_t)pos, n);
        CHECK(pread(fd, actual, n, pos) == (ssize_t)n);
        CHECK(memcmp(expected, actual, n) == 0);
        pos += (off_t)n;
    }
    CHECK(pread(fd, actual, 1, length) == 0);
}

static int full_sync;

static void stamp(int fd, const char *event)
{
    struct stat attr;
    CHECK(fstat(fd, &attr) == 0);
    printf("M3:grow-times-%s=%lld.%09ld:%lld.%09ld\n", event,
           (long long)attr.st_mtim.tv_sec, attr.st_mtim.tv_nsec,
           (long long)attr.st_ctim.tv_sec, attr.st_ctim.tv_nsec);
}

static void large(int dir, const char *phase, int arm)
{
    /* The 116th 4 KiB write still fits the genesis window. The next
     * growth graph must rotate, not merely consume a new root receipt. */
    const off_t prior = arm == 3 ? 116 * 4096 : before_cut;
    const size_t added = arm == 3 ? append_len : grain;
    char data[4096];
    const int linked = getenv("TIDEFS_GROW_LINKED") != NULL;
    if (!strcmp(phase, "growseed")) {
        int fd = openat(dir, "subdir/grow", O_WRONLY | O_CREAT | O_EXCL, 0644);
        CHECK(fd >= 0);
        for (off_t pos = 0; pos < prior;) {
            size_t n = prior - pos > (off_t)sizeof(data) ? sizeof(data) : (size_t)(prior - pos);
            pattern(data, (size_t)pos, n);
            if (write(fd, data, n) != (ssize_t)n) {
                fprintf(stderr, "growth seed stopped at %lld\n", (long long)pos);
                CHECK(0);
            }
            pos += (off_t)n;
        }
        CHECK(fsync(fd) == 0 && close(fd) == 0);
        if (linked)
            CHECK(linkat(dir, "subdir/grow", dir, "subdir/growalias", 0) == 0);
    } else if (!strcmp(phase, "growlive") || !strcmp(phase, "growfault")) {
        int fd = openat(dir, linked ? "subdir/growalias" : "subdir/grow",
                        O_RDWR | (linked ? O_APPEND : 0) | (full_sync ? O_SYNC : 0));
        CHECK(fd >= 0);
        check_large(fd, prior);
        off_t pos = linked ? 8 : prior;
        CHECK(lseek(fd, pos, SEEK_SET) == pos);
        ssize_t written;
        if (arm == 2) {
            // Cross two grains and leave an unconsumed suffix in the vector.
            char big[grain + 32];
            pattern(big, prior, sizeof(big));
            struct iovec vec[] = {{big, 11007}, {big + 11007, sizeof(big) - 11007}};
            written = writev(fd, vec, 2);
        } else {
            pattern(data, prior, added);
            written = write(fd, data, added);
        }
        if (!strcmp(phase, "growfault")) {
            CHECK(written == -1 && errno == EIO);
            CHECK(lseek(fd, 0, SEEK_CUR) == pos);
            CHECK(fsync(fd) == -1 && errno == EIO);
            CHECK(pread(fd, data, 1, 0) == -1 && errno == EIO);
        } else {
            CHECK(written == (ssize_t)added);
            CHECK(lseek(fd, 0, SEEK_CUR) == prior + (off_t)added);
            check_large(fd, prior + (off_t)added);
            if (full_sync) stamp(fd, "ack");
            else CHECK(fsync(fd) == 0);
            if (arm == 3) {
                // The new append cursor must also serve the next graph.
                int next = openat(dir, "subdir/after-window", O_CREAT | O_EXCL | O_WRONLY, 0644);
                CHECK(next >= 0 && close(next) == 0);
            }
        }
        CHECK(close(fd) == 0);
    } else {
        int fd = openat(dir, "subdir/grow", O_RDONLY);
        CHECK(fd >= 0);
        off_t size = !strcmp(phase, "growold") || !strcmp(phase, "growspanfuse") ? prior : prior + (off_t)added;
        check_large(fd, size);
        if (linked) {
            struct stat orig, alias;
            int other = openat(dir, "subdir/growalias", O_RDONLY);
            CHECK(other >= 0 && fstat(fd, &orig) == 0 && fstat(other, &alias) == 0);
            CHECK(orig.st_ino == alias.st_ino && orig.st_nlink == 2 && alias.st_nlink == 2);
            check_large(other, size);
            CHECK(close(other) == 0);
        }
        if (full_sync) stamp(fd, "cold");
        CHECK(close(fd) == 0);
    }
}

int main(int argc, char **argv)
{
    CHECK(argc == 4 || (argc == 5 && !strcmp(argv[4], "osync")));
    full_sync = argc == 5;
    const char *phase = argv[1];
    const int old = atoi(argv[3]);
    CHECK(old >= 0 && old <= 3);
    int dir = open(argv[2], O_RDONLY | O_DIRECTORY);
    CHECK(dir >= 0);
    if (old >= 2) {
        large(dir, phase, old);
    } else if (!strcmp(phase, "growseed")) {
        CHECK(close(openat(dir, "subdir/grow", O_WRONLY | O_CREAT | O_EXCL, 0644)) == 0);
    } else if (!strcmp(phase, "growlive") || !strcmp(phase, "growfault")) {
        struct stat st;
        char byte;
        int fd = openat(dir, "subdir/grow", O_RDWR | (full_sync ? O_SYNC : 0));
        int keep = openat(dir, "subdir/ordinary", O_RDONLY);
        CHECK(fd >= 0 && keep >= 0);
        check_file(fd, old);
        off_t pos = lseek(fd, 0, SEEK_END);
        CHECK(pos == (old ? (off_t)sizeof(prefix) - 1 : 0));
        if (old) {
            CHECK(pwrite(fd, "x", 1, pos + 1) == -1 && errno == EOPNOTSUPP);
        } else {
            /* The empty-file sparse write has a separate positive arm. */
            int ro = openat(dir, "subdir/grow", O_RDONLY);
            CHECK(ro >= 0);
            CHECK(pwrite(ro, "x", 1, pos + 1) == -1 && errno == EBADF);
            CHECK(close(ro) == 0);
        }
        CHECK(lseek(fd, 0, SEEK_CUR) == pos);
        check_file(fd, old);
        const char *data = old ? suffix : prefix;
        size_t len = strlen(data);
        if (!strcmp(phase, "growfault")) {
            CHECK(write(fd, data, len) == -1 && errno == EIO);
            CHECK(lseek(fd, 0, SEEK_CUR) == pos);
            CHECK(fstat(fd, &st) == -1 && errno == EIO);
            CHECK(pread(keep, &byte, 1, 0) == -1 && errno == EIO);
            CHECK(fsync(fd) == -1 && errno == EIO);
        } else {
            CHECK(write(fd, data, len) == (ssize_t)len);
            CHECK(lseek(fd, 0, SEEK_CUR) == pos + (off_t)len);
            check_file(fd, old + 1);
            if (full_sync) stamp(fd, "ack");
            else CHECK(fsync(fd) == 0);
            CHECK(pread(keep, &byte, 1, 0) == 1 && byte == 'o');
        }
        CHECK(close(fd) == 0 && close(keep) == 0);
    } else {
        int fd = openat(dir, "subdir/grow", O_RDONLY);
        CHECK(fd >= 0);
        check_file(fd, !strcmp(phase, "growold") ? old : old + 1);
        if (full_sync) stamp(fd, "cold");
        CHECK(close(fd) == 0);
    }
    CHECK(close(dir) == 0);
    printf("M3:checked-%s-%d\n", phase, old);
    return 0;
}
