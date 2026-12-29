// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Disposable QA only. Stop a known test worker at its native syscall entry;
// do not substitute bytes or syscall results. This also sees raw rustix calls.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <poll.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ptrace.h>
#include <linux/ptrace.h>
#include <sys/signalfd.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <sys/syscall.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <unistd.h>

struct worker { pid_t tid; int held, done, stopping; };
struct target { struct stat object; int seen; };
static struct worker workers[2];
static struct target targets[2];
static unsigned char marker[32];
static int nw, nt, mode, owner, armed, detached, releasing, sync_step;

static void die(const char *msg) { perror(msg); exit(2); }
static void reject(const char *msg) { fprintf(stderr, "%s\n", msg); exit(2); }

static int number(const char *s) {
    char *end;
    long n = strtol(s, &end, 10);
    if (*end || n <= 1 || n > INT_MAX) reject("invalid pid");
    return (int)n;
}

static int nibble(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    reject("invalid fixture marker");
    return 0;
}

static void trace(int request, pid_t tid, int signal) {
    if (ptrace(request, tid, NULL, (void *)(intptr_t)signal) < 0) die("ptrace worker");
}

static int match(const struct ptrace_syscall_info *s) {
    if (s->op != PTRACE_SYSCALL_INFO_ENTRY) return -1;
    if (mode == 'w' && s->entry.nr != SYS_pwrite64) return -1;
    if (mode == 's' && s->entry.nr != SYS_fsync) return -1;
    if (mode == 'p' && (sync_step > 1 || s->entry.nr != (unsigned long long)
                         (sync_step == 0 ? SYS_fdatasync : SYS_fsync))) return -1;
    if (mode == 'i' && (s->entry.nr != SYS_fcntl || s->entry.args[1] != F_GET_SEALS)) return -1;
    if ((mode == 'h' || mode == 'r' || mode == 'v') && (s->entry.nr != SYS_splice || !s->entry.args[1] || !s->entry.args[4])) return -1;
    // A standalone volume payload is a full 64 KiB allocation. Do
    // not release the sibling at the preceding map or receipt read.
    if (mode == 'v' && s->entry.args[4] < 65536) return -1;
    if (s->entry.args[0] > INT_MAX) return -1;
    char path[80];
    snprintf(path, sizeof(path), "/proc/%d/fd/%d", owner, (int)s->entry.args[0]);
    if (mode != 'h' && mode != 'i') {
        struct stat st;
        if (stat(path, &st) < 0) return -1;
        if (mode == 'p') {
            return st.st_dev == targets[0].object.st_dev && st.st_ino == targets[0].object.st_ino
                ? sync_step : -1;
        }
        for (int i = 0; i < nt; i++)
            if (!targets[i].seen && st.st_dev == targets[i].object.st_dev && st.st_ino == targets[i].object.st_ino)
                return i;
        return -1;
    }
    if (targets[0].seen) return -1;
    // Only the private provider's memfds. The write input starts at
    // zero; the read must borrow the original framed resident, not a
    // new file containing just the previously delivered 4 KiB.
    char link[128];
    ssize_t n = readlink(path, link, sizeof(link) - 1);
    if (n < 0) return -1;
    link[n] = '\0';
    if (strncmp(link, "/memfd:", 7)) return -1;
    int fd = open(path, O_RDONLY | O_CLOEXEC | O_NONBLOCK);
    if (fd < 0) return -1;
    int seals = fcntl(fd, F_GET_SEALS);
    unsigned char bytes[sizeof(marker)];
    int required = F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW;
    int matched = 0;
    if (seals >= 0 && (seals & required) == required) {
        if (mode == 'h') {
            struct stat st;
            if (s->entry.args[4] == 4096 && !fstat(fd, &st) && st.st_size > 4096 && st.st_size <= 0x102000) {
                size_t len = (size_t)st.st_size;
                const unsigned char *frame = mmap(NULL, len, PROT_READ, MAP_PRIVATE, fd, 0);
                if (frame == MAP_FAILED) die("map sealed fixture");
                const unsigned char *at = memmem(frame, len, marker, sizeof(marker));
                // The caller independently checks all returned bytes. Do
                // not mistake another frame, or a marker at zero, for this
                // file's retained extent.
                matched = at && at > frame && (size_t)(at - frame) <= len - 4096 &&
                    !memmem(at + 1, len - (size_t)(at + 1 - frame), marker, sizeof(marker));
                if (munmap((void *)frame, len)) die("unmap sealed fixture");
            }
        } else {
            matched = pread(fd, bytes, sizeof(bytes), 0) == (ssize_t)sizeof(bytes)
                && !memcmp(marker, bytes, sizeof(bytes));
        }
    }
    close(fd);
    return matched ? 0 : -1;
}

static void drain(void) {
    for (;;) {
        int status;
        pid_t tid = waitpid(-1, &status, __WALL | WNOHANG);
        if (tid == 0 || (tid < 0 && errno == ECHILD && releasing)) return;
        if (tid < 0) die("waitpid");
        struct worker *w = NULL;
        for (int i = 0; i < nw; i++) if (workers[i].tid == tid) w = &workers[i];
        if (!w || !WIFSTOPPED(status)) reject("provider worker exited");
        if (!w->stopping) {
            w->stopping = 1;
            if (++armed == nw) puts("READY");
        }
        int sig = WSTOPSIG(status);
        if (releasing) {
            trace(PTRACE_DETACH, tid, sig == (SIGTRAP | 0x80) || status >> 16 ? 0 : sig);
            w->done = 1;
            detached++;
        } else if (sig == (SIGTRAP | 0x80)) {
            struct ptrace_syscall_info info;
            if (ptrace(PTRACE_GET_SYSCALL_INFO, tid, sizeof(info), &info) < 0) die("syscall info");
            int i = match(&info);
            if (i >= 0) {
                if (mode != 'p') targets[i].seen = 1;
                w->held = 1;
                printf("HELD %d %d %llu %llu %llu %llu\n", i, tid,
                       (unsigned long long)info.entry.args[0],
                       (unsigned long long)info.entry.nr,
                       mode == 'w' ? (unsigned long long)info.entry.args[3] : 0ULL,
                       mode == 'w' ? (unsigned long long)info.entry.args[2] :
                       (mode == 'h' || mode == 'r' || mode == 'v') ? (unsigned long long)info.entry.args[4] : 0ULL);
            } else {
                trace(PTRACE_SYSCALL, tid, 0);
            }
        } else {
            trace(PTRACE_SYSCALL, tid, status >> 16 ? 0 : sig);
        }
    }
}

int main(int argc, char **argv) {
    // mode owner width TIDs... target(s) (member paths, or 32-byte hex for hot)
    if (argc < 6 || (strcmp(argv[1], "r") && strcmp(argv[1], "v") && strcmp(argv[1], "h") && strcmp(argv[1], "w") &&
                     strcmp(argv[1], "i") && strcmp(argv[1], "p") && strcmp(argv[1], "s")))
        reject("usage: gate r|h|w|i|p|s|v PROVIDER WIDTH TID... TARGET...");
    mode = argv[1][0];
    owner = number(argv[2]);
    if (strcmp(argv[3], "1") && strcmp(argv[3], "2")) reject("bad width");
    nw = argv[3][0] - '0';
    nt = argc - 4 - nw;
    if (nt < 1 || nt > 2 || ((mode == 'h' || mode == 'i') && nt != 1)) reject("wrong target count");
    if (mode == 'p' && (nw != 1 || nt != 1)) reject("checkpoint gate needs one Barrier worker and member");
    for (int i = 0; i < nt; i++) {
        const char *target = argv[4 + nw + i];
        if (mode != 'h' && mode != 'i') {
            struct stat *st = &targets[i].object;
            if (stat(target, st)) die("stat disposable member");
            if (mode == 'v') {
                if (nt != 1 || !S_ISBLK(st->st_mode) || major(st->st_rdev) != 7)
                    reject("expected one disposable loop member");
            } else if (!S_ISREG(st->st_mode)) reject("expected disposable regular file");
        } else {
            if (strlen(target) != 2 * sizeof(marker)) reject("wrong fixture marker size");
            for (size_t j = 0; j < sizeof(marker); j++)
                marker[j] = (unsigned char)(16 * nibble(target[2*j]) + nibble(target[2*j+1]));
        }
    }
    setvbuf(stdout, NULL, _IOLBF, 0);
    alarm(45);
    sigset_t mask;
    sigemptyset(&mask);
    sigaddset(&mask, SIGCHLD);
    if (sigprocmask(SIG_BLOCK, &mask, NULL)) die("sigprocmask");
    int sigfd = signalfd(-1, &mask, SFD_CLOEXEC | SFD_NONBLOCK);
    if (sigfd < 0) die("signalfd");
    for (int i = 0; i < nw; i++) {
        pid_t tid = number(argv[4 + i]);
        char path[80];
        snprintf(path, sizeof(path), "/proc/%d/task/%d", owner, tid);
        if (access(path, F_OK) || tid == owner || (i && workers[0].tid == tid))
            reject("not a distinct provider worker");
        workers[i].tid = tid;
        if (ptrace(PTRACE_SEIZE, tid, NULL, (void *)(uintptr_t)(PTRACE_O_TRACESYSGOOD | PTRACE_O_EXITKILL)) < 0)
            die("seize disposable provider worker");
        trace(PTRACE_INTERRUPT, tid, 0);
    }
    while (detached != nw) {
        struct pollfd fds[] = {{sigfd, POLLIN, 0}, {releasing ? -1 : STDIN_FILENO, POLLIN, 0}};
        if (poll(fds, 2, -1) < 0) {
            if (errno == EINTR) continue;
            die("poll");
        }
        if (fds[0].revents) {
            struct signalfd_siginfo signal_info;
            while (read(sigfd, &signal_info, sizeof(signal_info)) > 0) {}
            drain();
        }
        if (fds[1].revents) {
            char byte;
            if (read(STDIN_FILENO, &byte, 1) != 1 || armed != nw)
                reject("missing gate release");
            if ((byte == 'C' || byte == 'P') && mode == 'p' && sync_step == 0 && workers[0].held) {
                // P passes the file prefix, C passes checkpoint prepare.
                // Stay attached through the next barrier in either case.
                workers[0].held = 0;
                sync_step = byte == 'C';
                trace(PTRACE_SYSCALL, workers[0].tid, 0);
                continue;
            }
            if (byte != 'R') reject("invalid gate release");
            releasing = 1;
            for (int i = 0; i < nw; i++) {
                struct worker *w = &workers[i];
                if (w->held) {
                    trace(PTRACE_DETACH, w->tid, 0);
                    w->done = 1;
                    detached++;
                } else {
                    trace(PTRACE_INTERRUPT, w->tid, 0);
                }
            }
            drain();
        }
    }
    puts("RELEASED");
    return 0;
}
