/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <endian.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdatomic.h>
#include <string.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

// The small-frame reader may retry a *transfer* as a header and tail.
// A fault on the selected object must cover both modes of access. Keep
// the fault bound to that member and exact location until owner death.
static _Atomic off64_t failed = -1;
static _Atomic int persistent;

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *arm = getenv("TIDEFS_TEST_ORPHAN_ARM");
    const char *member = getenv("TIDEFS_TEST_ORPHAN_MEMBER");
    struct stat target, opened;
    if (arm && member && count >= 96 && (offset == atomic_load(&failed) || !access(arm, F_OK)) &&
        !stat(member, &target) && !fstat(fd, &opened) &&
        target.st_dev == opened.st_dev && target.st_ino == opened.st_ino) {
        if (offset >= 0 && offset == atomic_load(&failed)) {
            int blocked = atomic_load(&persistent);
            dprintf(STDERR_FILENO, "selected frame retry offset=%lld count=%zu blocked=%d\n",
                    (long long)offset, count, blocked);
            if (blocked) { errno = EIO; return -1; }
            atomic_store(&failed, -1);
            return real(fd, buf, count, offset);
        }
        FILE *file = fopen(arm, "r");
        if (file) {
            unsigned long long expected;
            char mode[8];
            int parsed = fscanf(file, "%7s %llu", mode, &expected);
            fclose(file);
            if (parsed != 2) _exit(82);
            int match = 0;
            if (!strcmp(mode, "marker")) {
                match = offset >= 0 && (unsigned long long)offset == expected;
            } else if (!strcmp(mode, "root") || !strcmp(mode, "once") || !strcmp(mode, "hold") ||
                       !strcmp(mode, "badroot") || !strcmp(mode, "quota")) {
                // The selecting barrier also reads the entire append, which
                // may start with this same record. That comparison runs on
                // the writer. Only Observe borrows the read-only member.
                int flags = fcntl(fd, F_GETFL);
                if (flags < 0) _exit(82);
                if ((flags & O_ACCMODE) != O_RDONLY) return real(fd, buf, count, offset);
                unsigned char prefix[104], choice[216], next[216];
                uint64_t generation;
                int table = !strcmp(mode, "quota");
                if (real(fd, prefix, sizeof prefix, offset) == sizeof prefix &&
                    !memcmp(prefix, "VLOSREC1", 8) &&
                    (table ? !memcmp(prefix + 96, "VQTA01", 6) : !memcmp(prefix + 96, "VFSROOT1", 8))) {
                    if (real(fd, choice, sizeof choice, 282624) != sizeof choice) _exit(82);
                    memcpy(&generation, choice, sizeof generation);
                    if (le64toh(generation) != expected) {
                        dprintf(STDERR_FILENO, "skipped frame %s generation=%llu expected=%llu\n",
                                mode, (unsigned long long)le64toh(generation), expected);
                    } else {
                        for (off64_t at = 286720; at <= 290816; at += 4096) {
                            if (real(fd, next, sizeof next, at) != sizeof next || memcmp(next, choice, sizeof next)) _exit(82);
                        }
                        match = 1;
                    }
                }
            } else _exit(82);
            if (match && !unlink(arm)) {
                if (!strcmp(mode, "badroot") || !strcmp(mode, "quota")) {
                    // A successful transfer of bad data is not a short read.
                    // Damage only the copy going into the sealed reply.
                    if (count <= 96 || real(fd, buf, count, offset) != (ssize_t)count) _exit(82);
                    ((unsigned char *)buf)[96] ^= 1;
                    atomic_store(&persistent, 1);
                    atomic_store(&failed, offset);
                    dprintf(STDERR_FILENO, "%s %llu changed copy at %lld count=%zu\n",
                            mode, expected, (long long)offset, count);
                    return count;
                }
                if (!strcmp(mode, "hold")) {
                    const char *release = getenv("TIDEFS_TEST_ORPHAN_RELEASE");
                    if (!release || count <= 96) _exit(82);
                    dprintf(STDERR_FILENO, "held selected root %llu at %lld count=%zu\n",
                            expected, (long long)offset, count);
                    for (int i = 0; i < 2000; i++) {
                        if (!access(release, F_OK)) return real(fd, buf, count, offset);
                        usleep(10000);
                    }
                    _exit(83);
                }
                if (strcmp(mode, "marker")) {
                    atomic_store(&persistent, !strcmp(mode, "root"));
                    atomic_store(&failed, offset);
                }
                dprintf(STDERR_FILENO, "%s %llu pread EIO at %lld count=%zu\n", mode, expected, (long long)offset, count);
                errno = EIO;
                return -1;
            }
        }
    }
    return real(fd, buf, count, offset);
}
