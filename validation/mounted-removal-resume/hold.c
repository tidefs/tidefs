// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static int is_member(int fd, const char *target)
{
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t size = readlink(link, actual, sizeof actual - 1);
    if (size < 0) return 0;
    actual[size] = '\0';
    return strcmp(target, actual) == 0;
}

static void hold(const char *ready)
{
    int marker = open(ready, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (marker < 0 || close(marker)) _exit(194);
    sleep(30);
    _exit(195);
}

// The owner writes and syncs each ordinary raw receipt on the same thread.
static _Thread_local int receipt_pending;
static _Thread_local int removal_intent_synced;

ssize_t write(int fd, const void *buf, size_t count)
{
    ssize_t (*real)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real) _exit(196);
    const char *target = getenv("TIDEFS_WAVE_PROJECTION_MEMBER");
    const char *arm = getenv("TIDEFS_WAVE_ARM");
    const char *ready = getenv("TIDEFS_WAVE_READY");
    // RecordHeader VLOSREC1 carries the object key at offset 56. This is
    // ObjectKey::from_name(b"__space_acct_manifest"), not a payload match.
    static const unsigned char manifest_key[32] = {
        0xa1, 0x3a, 0x21, 0x80, 0x93, 0x02, 0xd3, 0x66,
        0x13, 0x35, 0x71, 0x65, 0x9c, 0x7a, 0xa5, 0x14,
        0xca, 0x50, 0xfe, 0x5e, 0xe3, 0xc9, 0x29, 0x74,
        0x31, 0xc3, 0x41, 0x23, 0x73, 0xc2, 0x46, 0xf2,
    };
    if (target && arm && ready && count == 96 && !memcmp(buf, "VLOSREC1", 8) &&
        !memcmp((const unsigned char *)buf + 56, manifest_key, sizeof manifest_key) &&
        access(arm, F_OK) == 0 && is_member(fd, target))
        hold(ready);
    const char *receipt_member = getenv("TIDEFS_WAVE_RECEIPT_MEMBER");
    if (removal_intent_synced && receipt_member && arm && ready && count == 96 && !memcmp(buf, "VLOSREC1", 8) &&
        !memcmp((const unsigned char *)buf + 56, "TFSPRCPT", 8) &&
        access(arm, F_OK) == 0 && is_member(fd, receipt_member))
        receipt_pending = 1;
    return real(fd, buf, count);
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(197);
    int result = real(fd);
    if (receipt_pending && result == 0 &&
        is_member(fd, getenv("TIDEFS_WAVE_RECEIPT_MEMBER"))) {
        receipt_pending = 0;
        hold(getenv("TIDEFS_WAVE_READY"));
    }
    return result;
}

int fsync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real) _exit(191);
    int result = real(fd);
    const char *arm = getenv("TIDEFS_WAVE_ARM");
    const char *ready = getenv("TIDEFS_WAVE_READY");
    const char *target = getenv("TIDEFS_WAVE_MEMBER");
    if (result || !arm || !ready || !target || access(arm, F_OK)) return result;

    if (!is_member(fd, target)) return result;

    // Both label copies on the last member now carry the intent. Stop after
    // fsync returns from the kernel but before evacuation can start.
    unsigned char label[4096];
    off64_t end = lseek64(fd, 0, SEEK_END);
    const off64_t label_size = 256 * 1024;
    if (end < 2 * label_size) _exit(192);
    for (unsigned copy = 0; copy != 2; ++copy) {
        ssize_t got = pread64(fd, label, sizeof label, copy ? end - label_size : 0);
        if (got < 0) _exit(193);
        if (!memmem(label, got, "TFSDRM3\0", 8)) return result;
    }
    if (getenv("TIDEFS_WAVE_RECEIPT_MEMBER"))
        removal_intent_synced = 1;
    else
        hold(ready);
    return result;
}
