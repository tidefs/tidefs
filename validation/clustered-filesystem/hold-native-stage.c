/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* VM fixture: stop the real child at the exit of a successful rename STAGE.
 * Nothing is injected into the TideFS binary. Use its private endpoint only
 * while the issuing thread cannot reach PUBLISH on its own. */
#define _GNU_SOURCE
#include <errno.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/pidfd.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include "../../crates/tidefs-kmod-posix-vfs/quorum_endpoint.h"

static void fail(const char *where)
{
    perror(where);
    exit(1);
}

static int child_status(pid_t child)
{
    int status;
    pid_t waited;
    do {
        waited = waitpid(child, &status, 0);
    } while (waited < 0 && errno == EINTR);
    if (waited != child)
        fail("wait for controller");
    return status;
}

static void cut_at_staged_rename(pid_t child, int targetfd, unsigned long ticket)
{
    int pidfd = pidfd_open(child, 0);
    if (pidfd < 0)
        fail("open controller pidfd");
    int endpoint = pidfd_getfd(pidfd, targetfd, 0);
    if (endpoint < 0)
        fail("duplicate controller endpoint from stopped child");
    puts("FS-NATIVE-RENAME-STAGED");
    if (ioctl(endpoint, TQV_STOP, 0UL))
        fail("stop staged endpoint");
    int attempts = 0;
    for (;;) {
        int rc = ioctl(endpoint, TQV_PUBLISH, ticket);
        if (rc < 0 && errno == ESHUTDOWN)
            break;
        if (rc >= 0 || errno != EAGAIN || ++attempts == 100) {
            if (rc >= 0)
                errno = EPROTO;
            fail("staged ticket must not publish after STOP");
        }
        usleep(1000);
    }
    puts("FS-NATIVE-LATE-PUBLISH-REFUSED");
    close(endpoint);
    close(pidfd);
    if (kill(child, SIGKILL))
        fail("cut traced controller");
    int status = child_status(child);
    if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGKILL) {
        errno = EPROTO;
        fail("controller did not die from SIGKILL");
    }
    exit(128 + SIGKILL);
}

int main(int argc, char **argv)
{
    if (argc < 2 || strcmp(argv[1], "tidefsctl"))
        return 2;
    setvbuf(stdout, NULL, _IOLBF, 0);
    pid_t child = fork();
    if (child < 0)
        fail("fork controller");
    if (!child) {
        if (ptrace(PTRACE_TRACEME, 0, NULL, NULL) || raise(SIGSTOP))
            fail("stop new controller before exec");
        execv("/bin/tidefsctl", argv + 1);
        fail("exec controller");
    }
    int status = child_status(child);
    if (!WIFSTOPPED(status) || WSTOPSIG(status) != SIGSTOP) {
        errno = EPROTO;
        fail("missing initial controller stop");
    }
    if (ptrace(PTRACE_SETOPTIONS, child, NULL,
               PTRACE_O_TRACESYSGOOD | PTRACE_O_TRACEEXEC | PTRACE_O_EXITKILL))
        fail("set controller trace options");
    int sig = 0, staged_fd = -1;
    uintptr_t staged_address = 0;
    for (;;) {
        if (ptrace(PTRACE_SYSCALL, child, NULL, (long)sig))
            fail("resume controller to syscall boundary");
        status = child_status(child);
        if (!WIFSTOPPED(status)) {
            errno = EPROTO;
            fail("controller exited before staging a rename");
        }
        sig = WSTOPSIG(status);
        if ((unsigned int)status >> 16 == PTRACE_EVENT_EXEC) {
            sig = 0;
            continue;
        }
        if (sig != (SIGTRAP | 0x80))
            continue;
        sig = 0;
        struct __ptrace_syscall_info info;
        if (ptrace(PTRACE_GET_SYSCALL_INFO, child, sizeof(info), &info) < 0)
            fail("classify controller syscall boundary");
        if (info.op == PTRACE_SYSCALL_INFO_ENTRY) {
            staged_fd = -1;
            if (info.entry.nr == SYS_ioctl && info.entry.args[1] == TQV_STAGE) {
                staged_fd = (int)info.entry.args[0];
                staged_address = (uintptr_t)info.entry.args[2];
            }
        } else if (info.op == PTRACE_SYSCALL_INFO_EXIT && staged_fd >= 0) {
            if (!info.exit.is_error && info.exit.rval == 0) {
                struct tqv_message reply;
                for (size_t i = 0; i < 64; i += sizeof(long)) {
                    errno = 0;
                    long word = ptrace(PTRACE_PEEKDATA, child, (void *)(staged_address + i), NULL);
                    if (word == -1 && errno)
                        fail("read successful staged reply from stopped child");
                    memcpy((char *)&reply + i, &word, sizeof(word));
                }
                if (reply.operation == TQV_RENAME && !reply.status && reply.ticket)
                    cut_at_staged_rename(child, staged_fd, reply.ticket);
            }
            staged_fd = -1;
        }
    }
}
