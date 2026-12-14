// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>

#define GRAIN 131072
#define DATA 68157440

/* Only the private QA launcher preloads this library. Each path is under
 * the fixture directory; no thread or socket outside that fixture is gated. */
static const char *root;
static const char *mode;
static int second_socket = -1;
static int posts;

__attribute__((constructor)) static void fixture(void)
{
    root = getenv("TIDEFS_ARENA_QA_SPLIT_ROOT");
    mode = getenv("TIDEFS_ARENA_QA_SPLIT_MODE");
    if (!root || !mode) _exit(202);
}

static void path(char out[PATH_MAX], const char *name)
{
    int n = snprintf(out, PATH_MAX, "%s/%s", root, name);
    if (n < 0 || n >= PATH_MAX) _exit(203);
}

static int exists(const char *name)
{
    char file[PATH_MAX];
    path(file, name);
    return access(file, F_OK) == 0;
}

static void mark(const char *name)
{
    char file[PATH_MAX];
    path(file, name);
    int fd = open(file, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    if (fd < 0 || close(fd)) _exit(204);
}

static void wait_for(const char *name)
{
    for (unsigned i = 0; i < 6000; ++i) {
        if (exists(name)) return;
        nanosleep(&(const struct timespec){ .tv_nsec = 1000000 }, NULL);
    }
    fprintf(stderr, "split-post: timed out waiting for %s\n", name);
    _exit(205);
}

static int member(int fd, const char *name)
{
    char link[64], actual[PATH_MAX], expected[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    path(expected, name);
    return !strcmp(actual, expected);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(206);
    if (count != GRAIN || offset < DATA || !exists("arm")) return real(fd, buf, count, offset);
    const unsigned char marker = *(const unsigned char *)buf;
    if (marker == 0xc1 && member(fd, "member")) {
        mark("first.enter");
        wait_for("first.release");
    } else if (marker == 0xc2 && member(fd, "member")) {
        mark("second.enter");
        wait_for("second.release");
    } else if (marker == 0xd1 && member(fd, "peer-a")) {
        mark("peer-a.enter");
        wait_for("peer-a.release");
    } else if (marker == 0xd2 && member(fd, "peer-b")) {
        mark("peer-b.enter");
        wait_for("peer-b.release");
    }
    return real(fd, buf, count, offset);
}

ssize_t sendmsg(int fd, const struct msghdr *msg, int flags)
{
    ssize_t (*real)(int, const struct msghdr *, int) = dlsym(RTLD_NEXT, "sendmsg");
    if (!real) _exit(207);
    if (strcmp(mode, "host") && exists("arm") && msg->msg_iovlen == 1 && msg->msg_iov[0].iov_len == 112 &&
        !memcmp(msg->msg_iov[0].iov_base, "TIDARWK1\002", 9) ) {
        if (++posts != 2) return real(fd, msg, flags);
        // Observe host acceptance of the first write before attempting the second.
        wait_for("first.enter");
        if (!strcmp(mode, "unsent")) {
            mark("second.unsent");
            errno = EPIPE;
            return -1;
        }
        second_socket = fd;
        ssize_t sent = real(fd, msg, flags);
        if (!strcmp(mode, "uncertain") && sent == 112) {
            // Preserve the actual accepted write and drop only result reception.
            wait_for("second.enter");
            if (shutdown(fd, SHUT_RD)) _exit(208);
            mark("second.no-result");
        }
        return sent;
    }
    return real(fd, msg, flags);
}

ssize_t recvmsg(int fd, struct msghdr *msg, int flags)
{
    ssize_t (*real)(int, struct msghdr *, int) = dlsym(RTLD_NEXT, "recvmsg");
    if (!real) _exit(209);
    ssize_t received = real(fd, msg, flags);
    if (fd == second_socket && exists("arm")) {
        if (received == 0) {
            mark("second.eof");
            second_socket = -1;
        } else if (received == 8 && msg->msg_iovlen == 1 && *(const unsigned char *)msg->msg_iov[0].iov_base == 2) {
            mark("second.busy");
            second_socket = -1;
        }
    }
    return received;
}
