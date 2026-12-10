// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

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

ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real) _exit(191);
    const char *arm = getenv("TIDEFS_REPAIR_ARM");
    const char *ready = getenv("TIDEFS_REPAIR_READY");
    const char *member = getenv("TIDEFS_REPAIR_FIRST_MEMBER");
    // Receipt V3 stores the object key after magic and generation after epoch.
    // Park before any rewrite of this receipt, not on unrelated reclaim data.
    if (count < 56 || memcmp(buf, "TFSPRC3\0", 8) || !arm || !ready || !member ||
        !pool_member(fd, member)) return real(fd, buf, count);
    int keyfd = open(arm, O_RDONLY | O_CLOEXEC);
    if (keyfd < 0) return real(fd, buf, count);
    unsigned char key[32];
    ssize_t n = read(keyfd, key, sizeof key);
    if (close(keyfd) || n != sizeof key) _exit(192);
    if (memcmp((const unsigned char *)buf + 8, key, sizeof key)) return real(fd, buf, count);
    int out = open(ready, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (out < 0 || real(out, (const unsigned char *)buf + 48, 8) != 8 || close(out)) _exit(193);
    for (;;) pause();
}
