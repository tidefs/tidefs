// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Private nested-VM test only. Stop the real daemon at the first redo write,
// optionally making only the descriptor sector durable. The store-error
// case instead returns EIO with the earlier backup intent made durable.
#define _GNU_SOURCE
// This file defines the symbols instead of using libc fortified wrappers.
#undef _FORTIFY_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
#include <sys/stat.h>
#include <unistd.h>

static int member_path_is(int fd, const char *member)
{
    char proc[64], path[128];
    snprintf(proc, sizeof(proc), "/proc/self/fd/%d", fd);
    ssize_t len = readlink(proc, path, sizeof(path) - 1);
    if (len < 0)
        return 0;
    path[len] = '\0';
    return strcmp(path, member) == 0;
}

static ssize_t read_at(int fd, void *buf, size_t count, off64_t offset)
{
    const char *arena = getenv("TIDEFS_TEST_REDO_ARENA_EIO");
    const char *backup = getenv("TIDEFS_TEST_REDO_BACKUP_EIO");
    static int arena_injected, backup_injected;
    int *fault = NULL;
    if (arena && !arena_injected && count == 4096 && offset == strtoll(arena, NULL, 10))
        fault = &arena_injected;
    if (backup && !backup_injected && count >= 4096 && offset == strtoll(backup, NULL, 10))
        fault = &backup_injected;
    if (fault && member_path_is(fd, "/member/replayable")) {
        *fault = 1;
        int console = open("/dev/console", O_WRONLY | O_CLOEXEC);
        if (console < 0)
            _exit(88);
        dprintf(console, "\nINJECTED-REDO-READ-EIO %lld\n", (long long)offset);
        close(console);
        errno = EIO;
        return -1;
    }
    const char *target = getenv("TIDEFS_TEST_INTENT_READ_EIO");
    const char *second = getenv("TIDEFS_TEST_SECOND_READ_EIO");
    static int injected;
    if (target && count == 8192 &&
        (offset == strtoll(target, NULL, 10) ||
         (second && offset == strtoll(second, NULL, 10))) &&
        (second || getenv("TIDEFS_TEST_PERMANENT_READ_EIO") || !injected) &&
        member_path_is(fd, "/member/replayable")) {
        injected = 1;
        dprintf(STDERR_FILENO, "INJECTED-INTENT-READ-EIO %lld\n", (long long)offset);
        errno = EIO;
        return -1;
    }
    return syscall(SYS_pread64, fd, buf, count, offset);
}

ssize_t pread(int fd, void *buf, size_t count, off_t offset)
{
    return read_at(fd, buf, count, offset);
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    return read_at(fd, buf, count, offset);
}

/* Model writeback that persists only the submitted primary ahead of the
 * other dirty file pages. Never sync the file or wait for its writeback. */
static void persist_primary(int fd, const void *buf, off64_t offset)
{
    union {
        struct fiemap map;
        char storage[sizeof(struct fiemap) + sizeof(struct fiemap_extent)];
    } request = { .map = { .fm_start = offset, .fm_length = 4096, .fm_extent_count = 1 } };
    struct stat member, backing;
    int disk = open("/dev/vda", O_WRONLY | O_CLOEXEC | O_DIRECT | O_DSYNC);
    if (disk < 0 || fstat(fd, &member) || fstat(disk, &backing) ||
        !S_ISBLK(backing.st_mode) || member.st_dev != backing.st_rdev ||
        ioctl(fd, FS_IOC_FIEMAP, &request.map) || request.map.fm_mapped_extents != 1)
        _exit(88);
    const struct fiemap_extent *extent = request.map.fm_extents;
    if ((extent->fe_flags & ~FIEMAP_EXTENT_LAST) || extent->fe_logical > (unsigned long long)offset)
        _exit(88);
    unsigned long long delta = offset - extent->fe_logical;
    unsigned long long physical = extent->fe_physical + delta;
    if (delta + 4096 > extent->fe_length || physical % 4096)
        _exit(88);
    _Alignas(4096) char sector[4096];
    memcpy(sector, buf, sizeof(sector));
    if (syscall(SYS_pwrite64, disk, sector, sizeof(sector), physical) != sizeof(sector) || close(disk))
        _exit(88);
    dprintf(STDERR_FILENO, "PRIMARY-BYPASS file=%lld disk=%llu\n", (long long)offset, physical);
}

static ssize_t write_at(int fd, const void *buf, size_t count, off64_t offset)
{
    const char *target = getenv("TIDEFS_TEST_CUT_SEAL");
    const char *point = getenv("TIDEFS_TEST_CUT_POINT");
    if (point && (!strncmp(point, "bank-full-tail", sizeof("bank-full-tail") - 1) ||
                  !strcmp(point, "bank-repair-eio") || !strcmp(point, "bank-job-fenced"))) {
        if (target && count == 4096 && offset == strtoll(target, NULL, 10) &&
            member_path_is(fd, "/member/data")) {
            if (!strcmp(point, "bank-repair-eio")) {
                dprintf(STDERR_FILENO, "INJECTED-PACK-REPAIR-EIO\n");
                errno = EIO;
                return -1;
            }
            int prior = open("/run/bank-cut-prior", O_RDONLY | O_CLOEXEC);
            if (prior >= 0) {
                if (!strcmp(point, "bank-job-fenced")) {
                    close(prior);
                    dprintf(STDERR_FILENO, "INJECTED-PACK-PRIMARY-EIO\n");
                    errno = EIO;
                    return -1;
                }
                char digest[65];
                if (read(prior, digest, 64) != 64)
                    _exit(88);
                digest[64] = '\0';
                close(prior);
                // Every staged frame is already stable. Do not write or sync.
                dprintf(STDERR_FILENO, "POWER-CUT %s %s\n", point, digest);
                for (;;)
                    pause();
            } else if (errno != ENOENT) {
                _exit(88);
            }
        }
        return syscall(SYS_pwrite64, fd, buf, count, offset);
    }
    int reorder = point && !strcmp(point, "replayable-primary-order");
    size_t minimum = reorder || (point && !strcmp(point, "replayable-checkpoint-error")) ? 4096 : 4097;
    if (target && count >= minimum && offset == strtoll(target, NULL, 10)) {
        char proc[64], path[128];
        snprintf(proc, sizeof(proc), "/proc/self/fd/%d", fd);
        ssize_t len = readlink(proc, path, sizeof(path) - 1);
        if (len >= 0) {
            path[len] = '\0';
            if (strcmp(path, "/member/replayable") == 0) {
                char digest[65];
                int prior = open("/run/replayable-cut-prior", O_RDONLY | O_CLOEXEC);
                if (prior < 0 || read(prior, digest, 64) != 64)
                    _exit(88);
                close(prior);
                digest[64] = '\0';
                if (!point)
                    _exit(88);
                if (strcmp(point, "replayable-checkpoint-error") == 0) {
                    // The full backup package precedes this primary header.
                    // Make that copy durable, but do not store the header.
                    if (count != 4096 || fdatasync(fd) != 0)
                        _exit(88);
                    dprintf(STDERR_FILENO, "INJECTED-PRIMARY-REDO-EIO\n");
                    errno = EIO;
                    return -1;
                }
                if (strcmp(point, "replayable-store-error") == 0) {
                    // The primary store comes after the complete backup store.
                    // Persist the backup so cold replay has one exact copy.
                    if (fdatasync(fd) != 0)
                        _exit(88);
                    dprintf(STDERR_FILENO, "INJECTED-PRIMARY-INTENT-EIO\n");
                    errno = EIO;
                    return -1;
                }
                if (reorder) {
                    if (count != 4096)
                        _exit(88);
                    persist_primary(fd, buf, offset);
                } else if (strcmp(point, "replayable-partial") == 0 ||
                    strcmp(point, "replayable-checkpoint") == 0 ||
                    strcmp(point, "replayable-wide-checkpoint") == 0) {
                    if (syscall(SYS_pwrite64, fd, buf, 4096, offset) != 4096 ||
                        fdatasync(fd) != 0)
                        _exit(88);
                } else if (strcmp(point, "replayable-full-tail") == 0 ||
                           strcmp(point, "replayable-full-tail-repair") == 0) {
                    // Keep the staged arena bytes, but not a single seal byte.
                    if (fdatasync(fd) != 0)
                        _exit(88);
                } else if (strcmp(point, "replayable-before") != 0) {
                    _exit(88);
                }
                dprintf(STDERR_FILENO, "POWER-CUT %s %s\n", point, digest);
                for (;;)
                    pause();
            }
        }
    }
    return syscall(SYS_pwrite64, fd, buf, count, offset);
}

ssize_t pwrite(int fd, const void *buf, size_t count, off_t offset)
{
    return write_at(fd, buf, count, offset);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    return write_at(fd, buf, count, offset);
}
