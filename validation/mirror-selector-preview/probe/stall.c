#define _GNU_SOURCE
#include <dlfcn.h>
#include <endian.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static _Thread_local int selector = -1;
static _Thread_local int mine;
static _Thread_local int second;
static _Thread_local off64_t slot;
static _Thread_local unsigned char expected[80];
static void mark(const char *msg) {
    int console = open("/dev/console", O_WRONLY | O_CLOEXEC);
    if (console < 0 || dprintf(console, "M2:%s\n", msg) <= 0 || close(console)) _exit(70);
}
static int exists(const char *path) { return !access(path, F_OK); }
static int member(int fd) {
    struct stat s, a, b;
    if (fstat(fd, &s) || !S_ISBLK(s.st_mode) || stat("/dev/vda", &a) || stat("/dev/vdb", &b)) _exit(71);
    if (s.st_rdev == a.st_rdev) return 1;
    if (s.st_rdev == b.st_rdev) return 2;
    _exit(72);
}
static void wait_for(const char *path) {
    for (unsigned i = 0; i < 1000; ++i) {
        if (exists(path)) return;
        usleep(1000);
    }
    _exit(73);
}
static void inject(const char *msg) {
    mark(msg);
    int flag = open("/primary-failed", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (flag < 0 || close(flag)) _exit(77);
    errno = EIO;
}
ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t off) {
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(74);
    if (count != 80 || (off != 282624 && off != 286720) || !exists("/select-armed"))
        return real(fd, buf, count, off);
    uint64_t generation, birth; memcpy(&generation, buf, 8); memcpy(&birth, (const char *)buf+8, 8);
    generation = le64toh(generation); birth = le64toh(birth);
    if (!generation || !birth) _exit(75);
    second = off != 282624 + (off64_t)(generation & 1) * 4096;
    int sync_fault = exists("/fault-b");
    int active = (sync_fault || exists("/select-b")) ? 2 : 1;
    int fault = sync_fault || exists("/fault-a");
    mine = member(fd) == active;
    if (second && (!fault || mine)) _exit(80);
    if (!mine && !second) {
        int flag = open("/peer-parked", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (flag < 0 || close(flag)) _exit(76);
        if (!fault) for (;;) pause();
        wait_for("/primary-failed");
        usleep(30000);
    } else if (mine) {
        wait_for("/peer-parked");
        if (fault && !sync_fault) {
            inject("selector-primary-a-write-eio");
            return -1;
        }
    }
    ssize_t n = real(fd, buf, count, off);
    if (n == (ssize_t) count) {
        selector = fd; slot = off; memcpy(expected, buf, sizeof expected);
    }
    return n;
}
int fdatasync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    ssize_t (*get)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real || !get) _exit(78);
    if (fd == selector && mine && exists("/fault-b")) {
        selector = -1;
        inject("selector-primary-b-sync-eio");
        return -1;
    }
    int rc = real(fd);
    if (rc || fd != selector) return rc;
    unsigned char got[80];
    if (get(fd, got, sizeof got, slot) != sizeof got || memcmp(got, expected, sizeof got)) _exit(79);
    selector = -1;
    if (mine) {
        mark(exists("/select-b") ? "exact-first-selector-b" : "exact-first-selector-a");
        for (;;) pause();
    } else if (second) {
        off64_t first = 282624 + ((slot - 282624) ^ 4096);
        if (get(fd, got, sizeof got, first) != sizeof got || memcmp(got, expected, sizeof got)) _exit(81);
        mark("selector-peer-pair-durable-after-eio");
    }
    return rc;
}
