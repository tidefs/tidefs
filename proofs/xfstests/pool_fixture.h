/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_XFSTESTS_POOL_FIXTURE_H
#define TIDEFS_XFSTESTS_POOL_FIXTURE_H
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <sys/statfs.h>
#include <unistd.h>

/* The mount guard supplies its verified pool directory as an inherited fd. Never
 * reopen the mountpoint by name; a bind mount can have the same st_dev. */
typedef int (*pool_check)(int fd, unsigned int block);
static int run_pool_checks(int argc, char **argv, const pool_check *checks, size_t count)
{
    struct stat dev, dir;
    struct statfs fs;
    if (argc != 3) return 2;
    char *end;
    errno = 0;
    long arg = strtol(argv[1], &end, 10);
    if (errno || end == argv[1] || *end || arg < 0 || arg > INT_MAX) {
        fprintf(stderr, "expected an inherited pool directory descriptor\n"); return 2;
    }
    int dfd = (int)arg;
    int rc = 2;
    if (fstat(dfd, &dir) || stat(argv[2], &dev) || fstatfs(dfd, &fs) ||
        !S_ISDIR(dir.st_mode) || !S_ISBLK(dev.st_mode) || dir.st_dev != dev.st_rdev ||
        fs.f_type != 0x56494653 || fs.f_bsize < 512 || fs.f_bsize > 65536) {
        fprintf(stderr, "not the requested TideFS pool or unsupported block size\n");
        goto out;
    }
    for (size_t i = 0; i < count; i++) {
        char name[80];
        snprintf(name, sizeof(name), ".tidefs-range-%ld-%zu", (long)getpid(), i);
        int fd = openat(dfd, name, O_CREAT | O_EXCL | O_RDWR | O_NOFOLLOW, 0600);
        if (fd < 0) { perror("create fixture"); rc = 2; goto out; }
        rc = checks[i](fd, (unsigned int)fs.f_bsize);
        /* Do not remove a replacement in this private, serial guest row. */
        struct stat held, named;
        if (fstat(fd, &held) || fstatat(dfd, name, &named, AT_SYMLINK_NOFOLLOW) ||
            held.st_ino != named.st_ino || held.st_dev != named.st_dev) {
            fprintf(stderr, "fixture identity lost; preserving %s\n", name); rc = 2;
        } else if (unlinkat(dfd, name, 0)) { perror("remove fixture"); rc = 2; }
        if (close(fd)) { perror("close fixture"); rc = 2; }
        if (rc) break;
    }
out:
    if (close(dfd)) { perror("close pool directory"); rc = 2; }
    return rc;
}
#endif
