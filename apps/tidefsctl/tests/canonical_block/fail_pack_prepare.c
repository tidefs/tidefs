// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static int fail_once(void)
{
    const char *marker = getenv("TIDEFS_TEST_AUX_PACK_FAULT");
    if (!marker) return 0;
    int notice = open(marker, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (notice < 0) return 0;
    close(notice);
    errno = EIO;
    return 1;
}

static ssize_t fd_path(int fd, char *path, size_t capacity)
{
    char proc[64];
    snprintf(proc, sizeof(proc), "/proc/self/fd/%d", fd);
    return readlink(proc, path, capacity);
}

/* rustix may use raw openat; fault the identity check on the freshly
   reopened stage. No authority or foreground fd matches this predicate. */
static int fail_stage_stat(int fd)
{
    const char *stage = getenv("TIDEFS_TEST_PACK_STAGE");
    if (!stage || !getenv("TIDEFS_TEST_AUX_PACK_STAGE_ID_FAULT") ||
        (fcntl(fd, F_GETFL) & O_ACCMODE) != O_RDONLY) return 0;
    char path[4096];
    ssize_t n = fd_path(fd, path, sizeof(path));
    return n > 0 && (size_t)n == strlen(stage) && !memcmp(path, stage, (size_t)n) && fail_once();
}

int statx(int fd, const char *path, int flags, unsigned int mask, struct statx *st)
{
    int (*real_stat)(int, const char *, int, unsigned int, struct statx *) =
        dlsym(RTLD_NEXT, "statx");
    if ((flags & AT_EMPTY_PATH) && !*path && fail_stage_stat(fd)) return -1;
    return real_stat(fd, path, flags, mask, st);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real_write)(int, const void *, size_t, off64_t) =
        dlsym(RTLD_NEXT, "pwrite64");
    const char *dir = getenv("TIDEFS_TEST_AUX_PACK_DIR");
    if (dir && !getenv("TIDEFS_TEST_AUX_PACK_SYNC_FAULT") &&
        !getenv("TIDEFS_TEST_AUX_PACK_STAGE_ID_FAULT") &&
        !getenv("TIDEFS_TEST_PACK_RENAMED") && !getenv("TIDEFS_TEST_AUX_RETIRING_PACK") && count == 4096 && offset == 8192) {
        char path[4096];
        ssize_t n = fd_path(fd, path, sizeof(path));
        size_t len = strlen(dir);
        if (n > 0 && (size_t)n > len && !memcmp(path, dir, len) && path[len] == '/' && fail_once())
            return -1;
    }
    return real_write(fd, buf, count, offset);
}

int fsync(int fd)
{
    int (*real_sync)(int) = dlsym(RTLD_NEXT, "fsync");
    const char *dir = getenv("TIDEFS_TEST_AUX_PACK_DIR");
    const char *retiring = getenv("TIDEFS_TEST_AUX_RETIRING_PACK");
    const char *renamed = getenv("TIDEFS_TEST_PACK_RENAMED");
    if (dir && (getenv("TIDEFS_TEST_AUX_PACK_SYNC_FAULT") || retiring || renamed)) {
        char path[4096];
        ssize_t n = fd_path(fd, path, sizeof(path));
        if (n > 0 && (size_t)n == strlen(dir) && !memcmp(path, dir, (size_t)n)) {
            const char *stage = getenv("TIDEFS_TEST_PACK_STAGE");
            struct stat staged;
            if (renamed) {
                if (lstat(renamed, &staged) == 0 && S_ISREG(staged.st_mode) && fail_once()) return -1;
            } else if (!retiring && (!stage || lstat(stage, &staged) == 0) && fail_once()) {
                return -1;
            }
            /* The fixture arms this symlink only after the pack serves reads.
               A dangling link distinguishes a retirement from a publish sync. */
            struct stat st;
            if (retiring && lstat(retiring, &st) == 0 && S_ISLNK(st.st_mode) &&
                stat(retiring, &st) < 0 && errno == ENOENT) {
                if (fail_once() || getenv("TIDEFS_TEST_AUX_RETIRE_PERSISTENT")) {
                    errno = EIO;
                    return -1;
                }
            }
        }
    }
    return real_sync(fd);
}
