/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Pause or fail a named guest write at an exact member operation. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define RAW_CHOICE_BYTES 216

/* after-commit is used only for the append-only virtiofs member. */
enum { INITIAL, TRACK_ROOT, PRIMARY_WRITTEN, DONE, TRACK_MEMBER_SYNC,
       TRACK_RECEIPT, FIRST_RECEIPT_WRITTEN };
static _Thread_local int phase, member_fd;
static _Thread_local unsigned char selected[RAW_CHOICE_BYTES];
static _Thread_local off64_t first_slot;
/* The two fixed raw receipt slots, not the raw inventory/span selectors. */
#define RECEIPT_SLOT0 282624
#define RECEIPT_SLOT1 286720
#define RECEIPT_WITNESS 290816

static unsigned long long le64(const unsigned char *p)
{
    unsigned long long n = 0;
    for (unsigned i = 0; i != 8; ++i)
        n |= (unsigned long long)p[i] << (8 * i);
    return n;
}

static void hold(const char *fifo, const char *marker)
{
    if (dprintf(STDERR_FILENO, "%s\n", marker) < 0)
        _exit(81);
    int gate = open(fifo, O_RDONLY | O_CLOEXEC);
    char byte;
    if (gate < 0 || read(gate, &byte, 1) != 1 || byte != 'x' || close(gate) != 0)
        _exit(82);
    if (dprintf(STDERR_FILENO, "guest-block release-member-write\n") < 0)
        _exit(83);
}

/* The funded raw path uses a direct fdatasync syscall, not a libc symbol.
 * Arm only the publishing thread and its verified member descriptor. Once
 * armed, the kernel refuses either sync on that descriptor until owner exit.
 */
static void fail_member_barriers(int fd)
{
#if __BYTE_ORDER__ == __ORDER_LITTLE_ENDIAN__
    struct sock_filter filter[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_fdatasync, 1, 0),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_fsync, 0, 3),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[0])),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (unsigned)fd, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EIO),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog prog = { .len = sizeof filter / sizeof filter[0], .filter = filter };
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) ||
        prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &prog))
        _exit(86);
#else
    (void)fd;
    _exit(86);
#endif
}

ssize_t pwrite64(int fd, const void *buf, size_t n, off64_t off)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real)
        _exit(80);
    const char *path = getenv("TIDEFS_TEST_GUEST_MEMBER");
    const char *fifo = getenv("TIDEFS_TEST_GUEST_WRITE_GATE");
    const int failure = getenv("TIDEFS_TEST_GUEST_FAIL_PAYLOAD_SYNC") != NULL;
    const int late = getenv("TIDEFS_TEST_GUEST_FAIL_SECOND_RECEIPT") != NULL;
    const int named = late || failure || getenv("TIDEFS_TEST_GUEST_NAMED") != NULL;
    if (phase == INITIAL && path && (fifo || failure || late) &&
        (named ? n >= 64 : n == 4096)) {
        unsigned char cookie[64];
        memset(cookie, 0xcb, sizeof(cookie));
        struct stat target, dest;
        if (memmem(buf, n, cookie, sizeof(cookie)) && stat(path, &target) == 0 &&
            fstat(fd, &dest) == 0 && target.st_dev == dest.st_dev && target.st_ino == dest.st_ino) {
            member_fd = fd;
            if (getenv("TIDEFS_TEST_GUEST_HOLD_AFTER_COMMIT")) {
                phase = TRACK_ROOT;
            } else if (late) {
                phase = TRACK_RECEIPT;
            } else if (failure) {
                phase = TRACK_MEMBER_SYNC;
            } else {
                phase = DONE;
                hold(fifo, "guest-block hold-member-write");
            }
        }
    }
    if (fd == member_fd && n == sizeof selected &&
        (off == RECEIPT_SLOT0 || off == RECEIPT_SLOT1)) {
        const unsigned char *bytes = buf;
        if (phase == TRACK_RECEIPT) {
            unsigned long long generation = le64(bytes);
            unsigned char witness[sizeof selected];
            if (!generation || !le64(bytes + 8) ||
                off != ((generation & 1) ? RECEIPT_SLOT1 : RECEIPT_SLOT0) ||
                pread64(fd, witness, n, RECEIPT_WITNESS) != (ssize_t)n ||
                memcmp(witness, bytes, n))
                _exit(87);
            ssize_t written = real(fd, buf, n, off);
            if (written != (ssize_t)n)
                _exit(88);
            memcpy(selected, bytes, n);
            first_slot = off;
            phase = FIRST_RECEIPT_WRITTEN;
            return written;
        }
        if (phase == FIRST_RECEIPT_WRITTEN) {
            /* Both normal writes precede the publication barrier. Verify
             * what the first write installed, without adding a sync here. */
            unsigned char before[sizeof selected], first[sizeof selected];
            if (off == first_slot || memcmp(bytes, selected, n) ||
                pread64(fd, first, n, first_slot) != (ssize_t)n ||
                memcmp(first, selected, n) ||
                pread64(fd, before, n, off) != (ssize_t)n ||
                le64(before) + 1 != le64(selected))
                _exit(89);
            phase = DONE;
            if (dprintf(STDERR_FILENO,
                        "guest-block verified-first-receipt offset=%lld generation=%llu\n",
                        (long long)first_slot, le64(selected)) < 0 ||
                dprintf(STDERR_FILENO,
                        "guest-block fail-second-receipt offset=%lld generation=%llu\n",
                        (long long)off, le64(selected)) < 0)
                _exit(90);
            errno = EIO;
            return -1;
        }
    }
    ssize_t written = real(fd, buf, n, off);
    if (phase == TRACK_MEMBER_SYNC && fd == member_fd) {
        if (written != (ssize_t)n)
            _exit(85);
        unsigned char a[sizeof selected], b[sizeof selected];
        if (pread64(fd, a, sizeof a, RECEIPT_SLOT0) != sizeof a ||
            pread64(fd, b, sizeof b, RECEIPT_SLOT1) != sizeof b ||
            memcmp(a, b, sizeof a) || !le64(a))
            _exit(91);
        phase = DONE;
        fail_member_barriers(fd);
        if (dprintf(STDERR_FILENO,
                    "guest-block armed member sync EIO after payload generation=%llu\n",
                    le64(a)) < 0)
            _exit(84);
    }
    if (phase == TRACK_ROOT && fd == member_fd && (off == 4096 || off == 8192) &&
        n == 4096 && written == 4096 && !memcmp(buf, "TIDEROOT", 8))
        phase = PRIMARY_WRITTEN;
    return written;
}

int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real)
        _exit(80);
    int rc = real(fd);
    if (rc == 0 && phase == PRIMARY_WRITTEN && fd == member_fd) {
        phase = DONE;
        hold(getenv("TIDEFS_TEST_GUEST_WRITE_GATE"), "guest-virtiofs hold-after-primary-sync");
    }
    return rc;
}
