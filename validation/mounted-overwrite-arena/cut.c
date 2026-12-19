// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <dirent.h>
#include <poll.h>
#include <stdint.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define FRAME 4096
#define GRAIN 131072
#define DATA 68157440
#define NORMAL_A 282624
#define NORMAL_B 286720
#define WITNESS 290816

static _Thread_local int witness_fd = -1;

static int selected_member(int fd, const char *member)
{
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t size = readlink(link, actual, sizeof actual - 1);
    if (size < 0) return 0;
    actual[size] = '\0';
    return !strcmp(member, actual);
}

static void park_at(const char *ready)
{
    int fd = ready ? open(ready, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600) : -1;
    if (fd < 0 || close(fd)) _exit(191);
    const char *release = getenv("TIDEFS_ARENA_QA_RELEASE");
    if (!release) for (;;) pause();
    while (access(release, F_OK)) nanosleep(&(const struct timespec){ .tv_nsec = 1000000 }, NULL);
}

static void park(void) { park_at(getenv("TIDEFS_ARENA_QA_READY")); }

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(192);
    const char *arm = getenv("TIDEFS_ARENA_QA_ARM");
    const char *member = getenv("TIDEFS_ARENA_QA_MEMBER");
    const char *stage = getenv("TIDEFS_ARENA_QA_STAGE");
    if (count == GRAIN && offset >= DATA && arm && member && stage && !strcmp(stage, "body") &&
        ((const unsigned char *)buf)[0] == 0xc1 && !access(arm, F_OK) && selected_member(fd, member)) park();
    if (count == GRAIN && offset >= DATA && arm && member && stage && !strcmp(stage, "held-pair") &&
        !access(arm, F_OK) && selected_member(fd, member)) {
        unsigned char tag = ((const unsigned char *)buf)[0];
        if (tag == 0xc1) park();
        if (tag == 0xd2) park_at(getenv("TIDEFS_ARENA_QA_READY_PEER"));
    }
    ssize_t written = real(fd, buf, count, offset);
    if (written != FRAME || count != FRAME || !arm || !member || !stage ||
        (offset != WITNESS && offset != NORMAL_A && offset != NORMAL_B) ||
        memcmp(buf, "TIDERNG1", 8) || access(arm, F_OK) || !selected_member(fd, member)) return written;
    if (!strcmp(stage, "witness") && offset == WITNESS) witness_fd = fd;
    // Do not add a barrier here. This cut tests process death, with the
    // kernel retaining the just-written normal copy, not loss of power.
    if (!strcmp(stage, "one-normal") && offset != WITNESS) park();
    return written;
}

int fdatasync(int fd)
{
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(193);
    int result = real(fd);
    if (!result && fd == witness_fd) {
        witness_fd = -1;
        park();
    }
    return result;
}

// Freeze only this MKDIR at the real FUSE ingress until both independent
// host responses are readable. The owner still has to collect and verify
// those replies; the gate does not supply or consume them.
ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t (*real)(int, void *, size_t) = dlsym(RTLD_NEXT, "read");
    if (!real) _exit(194);
    ssize_t size = real(fd, buf, count);
    const char *ingress = getenv("TIDEFS_ARENA_QA_INGRESS");
    const char *peer = getenv("TIDEFS_ARENA_QA_PEER");
    const char *arm = getenv("TIDEFS_ARENA_QA_ARM");
    uint32_t opcode;
    if (size < 40 || !ingress || !peer || !arm || access(arm, F_OK) || !selected_member(fd, "/dev/fuse")) return size;
    memcpy(&opcode, (char *)buf + sizeof(uint32_t), sizeof(opcode));
    if (opcode != 9) return size;
    DIR *fds = opendir("/proc/self/fd");
    if (!fds) _exit(195);
    struct pollfd waits[2];
    int n = 0;
    struct dirent *entry;
    while ((entry = readdir(fds))) {
        char *end;
        long candidate = strtol(entry->d_name, &end, 10);
        if (*end || candidate < 0 || candidate > INT_MAX) continue;
        struct sockaddr_un address = {0};
        socklen_t len = sizeof address;
        if (!getpeername((int)candidate, (struct sockaddr *)&address, &len) &&
            address.sun_family == AF_UNIX && !strcmp(address.sun_path, peer)) {
            if (n == 2) _exit(196);
            waits[n++] = (struct pollfd){ .fd = (int)candidate, .events = POLLIN };
        }
    }
    if (closedir(fds) || n != 2) _exit(197);
    int marker = open(ingress, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    if (marker < 0 || close(marker)) _exit(198);
    // Wait independently: poll returns when any one descriptor is ready.
    for (int i = 0; i < n; ++i)
        if (poll(waits + i, 1, 8000) != 1 || !(waits[i].revents & POLLIN)) _exit(199);
    return size;
}
