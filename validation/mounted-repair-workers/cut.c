// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

// The repair and its record appends run on the same live-owner thread.
static _Thread_local int receipt_fd = -1;
static _Thread_local unsigned char generation[8];
static _Thread_local off64_t payload_offset;

static int pool_member(int fd, const char *path)
{
    const char *other = getenv("TIDEFS_REPAIR_SECOND_MEMBER");
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    return !strcmp(path, actual) || (other && !strcmp(other, actual));
}

static void park(const unsigned char *generation_bytes)
{
    const char *ready = getenv("TIDEFS_REPAIR_READY");
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!ready || !real) _exit(191);
    int out = open(ready, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (out < 0 || real(out, generation_bytes, 8) != 8 || close(out)) _exit(193);
    for (;;) pause();
}

ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real) _exit(191);
    const char *arm = getenv("TIDEFS_REPAIR_ARM");
    const char *member = getenv("TIDEFS_REPAIR_FIRST_MEMBER");
    // Receipt V3 stores the object key after magic and generation after epoch.
    if (count < 56 || memcmp(buf, "TFSPRC3\0", 8) || !arm || !member ||
        !pool_member(fd, member)) return real(fd, buf, count);
    int keyfd = open(arm, O_RDONLY | O_CLOEXEC);
    if (keyfd < 0) return real(fd, buf, count);
    unsigned char key[32];
    ssize_t n = read(keyfd, key, sizeof key);
    if (close(keyfd) || n != sizeof key) _exit(192);
    if (memcmp((const unsigned char *)buf + 8, key, sizeof key)) return real(fd, buf, count);
    const unsigned char *new_generation = (const unsigned char *)buf + 48;
    if (!getenv("TIDEFS_REPAIR_CUT_AFTER_SYNC")) park(new_generation);
    // Reaching a second replacement write before fdatasync would not establish
    // this cut. Fail rather than report a different boundary as a success.
    if (receipt_fd >= 0) _exit(194);
    payload_offset = lseek64(fd, 0, SEEK_CUR);
    if (payload_offset < 96) _exit(195);
    n = real(fd, buf, count);
    if (n >= 0 && (size_t)n == count) {
        memcpy(generation, new_generation, sizeof generation);
        receipt_fd = fd;
    }
    return n;
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(191);
    int status = real(fd);
    if (status == 0 && fd == receipt_fd) {
        unsigned char record[96 + 56];
        if (pread64(fd, record, sizeof record, payload_offset - 96) != sizeof record ||
            memcmp(record, "VLOSREC1", 8) || record[15] != 0 ||
            memcmp(record + 96, "TFSPRC3\0", 8) ||
            memcmp(record + 96 + 48, generation, sizeof generation)) _exit(196);
        park(generation);
    }
    return status;
}
