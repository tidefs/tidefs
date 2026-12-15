// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Hold a selected kernel request between receive and dispatch in the test holder. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <linux/fuse.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mount.h>
#include <sys/stat.h>
#include <unistd.h>

static void hold_request(unsigned long long node)
{
    const char *held = getenv("TIDEFS_TEST_FUSE_OPEN_HELD");
    const char *resume = getenv("TIDEFS_TEST_FUSE_OPEN_RESUME");
    if (!held || !resume)
        _exit(81);
    FILE *marker = fopen(held, "wx");
    if (!marker || fprintf(marker, "%llu\n", node) < 0 || fclose(marker))
        _exit(82);
    for (unsigned i = 0; i < 8000; i++) {
        if (unlink(resume) == 0)
            return;
        usleep(1000);
    }
    _exit(83);
}

int poll(struct pollfd *fds, nfds_t n, int timeout)
{
    int (*real_poll)(struct pollfd *, nfds_t, int) = dlsym(RTLD_NEXT, "poll");
    const char *arm = getenv("TIDEFS_TEST_FUSE_OPEN_ARM");
    struct stat stream, device;
    if (!real_poll)
        _exit(80);
    int result = real_poll(fds, n, timeout);
    if (getenv("TIDEFS_TEST_FUSE_BEFORE_INIT") && n == 2 && timeout == -1 &&
        !fstat(fds[1].fd, &stream) && S_ISCHR(stream.st_mode) &&
        !stat("/dev/fuse", &device) && stream.st_rdev == device.st_rdev) {
        if (result != 2 || !(fds[0].revents & POLLIN) || !(fds[1].revents & POLLIN))
            _exit(85);
        fputs("FUSE device and stop descriptor both readable before first receive\n", stderr);
    }
    if (result != 1 || n != 2 || timeout != -1 || fds[0].revents ||
        fds[1].revents != POLLIN || !getenv("TIDEFS_TEST_FUSE_EMPTY_RECEIVE") ||
        !arm || access(arm, F_OK) || fstat(fds[1].fd, &stream) || stat("/dev/fuse", &device) ||
        !S_ISCHR(stream.st_mode) || stream.st_rdev != device.st_rdev || unlink(arm))
        return result;
    hold_request(0);
    /* Confirm cancellation emptied the kernel queue. Return the original
       readiness result without consuming any request in the shim. */
    struct pollfd fuse = { .fd = fds[1].fd, .events = POLLIN };
    if (real_poll(&fuse, 1, 0) != 0)
        _exit(84);
    fputs("FUSE device no longer readable after caller cancellation\n", stderr);
    return result;
}

ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t (*real_read)(int, void *, size_t) = dlsym(RTLD_NEXT, "read");
    struct fuse_in_header header;
    struct stat stream, device;
    const char *arm = getenv("TIDEFS_TEST_FUSE_OPEN_ARM");
    if (!real_read)
        _exit(80);
    ssize_t n = real_read(fd, buf, count);
    if (n > 0 && getenv("TIDEFS_TEST_FUSE_BEFORE_INIT") &&
        !fstat(fd, &stream) && S_ISCHR(stream.st_mode) &&
        !stat("/dev/fuse", &device) && stream.st_rdev == device.st_rdev)
        _exit(86);
    if (n < (ssize_t)sizeof(header) || !arm || access(arm, F_OK) != 0 ||
        getenv("TIDEFS_TEST_FUSE_EMPTY_RECEIVE"))
        return n;
    memcpy(&header, buf, sizeof(header));
    int rename = getenv("TIDEFS_TEST_FUSE_RENAME") != NULL;
    unsigned opcode = getenv("TIDEFS_TEST_FUSE_OPENDIR") ? FUSE_OPENDIR : FUSE_OPEN;
    if (getenv("TIDEFS_TEST_FUSE_LOOKUP"))
        opcode = FUSE_LOOKUP;
    if (getenv("TIDEFS_TEST_FUSE_GETATTR"))
        opcode = FUSE_GETATTR;
    if (getenv("TIDEFS_TEST_FUSE_WRITE"))
        opcode = FUSE_WRITE;
    if (getenv("TIDEFS_TEST_FUSE_SETATTR"))
        opcode = FUSE_SETATTR;
    if (getenv("TIDEFS_TEST_FUSE_FSYNC"))
        opcode = FUSE_FSYNC;
    if (getenv("TIDEFS_TEST_FUSE_FSYNCDIR"))
        opcode = FUSE_FSYNCDIR;
    if (getenv("TIDEFS_TEST_FUSE_SYNCFS"))
        opcode = FUSE_SYNCFS;
    int match = rename ? header.opcode == FUSE_RENAME || header.opcode == FUSE_RENAME2
                       : header.opcode == opcode;
    if (!match || header.len != (size_t)n ||
        fstat(fd, &stream) || stat("/dev/fuse", &device) ||
        !S_ISCHR(stream.st_mode) || stream.st_rdev != device.st_rdev || unlink(arm))
        return n;
    hold_request(header.nodeid);
    return n;
}

/* Mount setup checks this device after acquiring its grant and before
   sending the first observation. These wrappers do not change its metadata. */
static void hold_setup(const char *path)
{
    static unsigned setup_checks;
    const char *arm = getenv("TIDEFS_TEST_FUSE_OPEN_ARM");
    if (!getenv("TIDEFS_TEST_FUSE_SETUP") || !arm || strcmp(path, "/dev/fuse") != 0)
        return;
    if (getenv("TIDEFS_TEST_FUSE_SETUP_SECOND") && setup_checks++ == 0)
        return;
    if (unlink(arm) == 0)
        hold_request(0);
}

int statx(int dirfd, const char *path, int flags, unsigned int mask, struct statx *out)
{
    int (*real_statx)(int, const char *, int, unsigned int, struct statx *) = dlsym(RTLD_NEXT, "statx");
    if (!real_statx)
        _exit(80);
    int result = real_statx(dirfd, path, flags, mask, out);
    if (result == 0)
        hold_setup(path);
    return result;
}

int stat64(const char *path, struct stat64 *out)
{
    int (*real_stat64)(const char *, struct stat64 *) = dlsym(RTLD_NEXT, "stat64");
    if (!real_stat64)
        _exit(80);
    int result = real_stat64(path, out);
    if (result == 0)
        hold_setup(path);
    return result;
}

/* Remove the fixture's empty target after libfuse resolves it. Record
   the real syscall result rather than injecting an error. */
int mount(const char *source, const char *target, const char *type,
          unsigned long flags, const void *data)
{
    int (*real_mount)(const char *, const char *, const char *, unsigned long, const void *) =
        dlsym(RTLD_NEXT, "mount");
    if (!real_mount)
        _exit(80);
    const char *refuse = getenv("TIDEFS_TEST_FUSE_REFUSE_TARGET");
    const char *before_init = getenv("TIDEFS_TEST_FUSE_BEFORE_INIT");
    if (!type || (strcmp(type, "fuse") && strncmp(type, "fuse.", 5)))
        return real_mount(source, target, type, flags, data);
    if (before_init && !strcmp(target, before_init)) {
        int result = real_mount(source, target, type, flags, data);
        if (result == 0)
            hold_request(0);
        return result;
    }
    if (!refuse || strcmp(target, refuse))
        return real_mount(source, target, type, flags, data);
    const char *held = getenv("TIDEFS_TEST_FUSE_OPEN_HELD");
    if (!held || rmdir(target))
        _exit(81);
    int result = real_mount(source, target, type, flags, data);
    int saved = errno;
    FILE *marker = fopen(held, "wx");
    if (!marker || fprintf(marker, "%d %d\n", result, saved) < 0 || fclose(marker))
        _exit(82);
    errno = saved;
    return result;
}
