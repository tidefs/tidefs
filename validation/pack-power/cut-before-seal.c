// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Private nested-VM test only. Stop the real daemon at the first redo write,
// optionally making only the descriptor sector durable. The store-error
// case instead returns EIO with the earlier backup intent made durable.
#define _GNU_SOURCE
// This file defines the symbols instead of using libc fortified wrappers.
#undef _FORTIFY_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

static int replayable_member(int fd)
{
    char proc[64], path[128];
    snprintf(proc, sizeof(proc), "/proc/self/fd/%d", fd);
    ssize_t len = readlink(proc, path, sizeof(path) - 1);
    if (len < 0)
        return 0;
    path[len] = '\0';
    return strcmp(path, "/member/replayable") == 0;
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
    if (fault && replayable_member(fd)) {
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
        replayable_member(fd)) {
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

static ssize_t write_at(int fd, const void *buf, size_t count, off64_t offset)
{
    const char *target = getenv("TIDEFS_TEST_CUT_SEAL");
    const char *point = getenv("TIDEFS_TEST_CUT_POINT");
    size_t minimum = point && !strcmp(point, "replayable-checkpoint-error") ? 4096 : 4097;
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
                if (strcmp(point, "replayable-partial") == 0 ||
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
