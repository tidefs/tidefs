/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Hold only the serving thread, in a disposable carrier VM. The independent
 * authenticated observer stays runnable. No changes to the holder binary. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ptrace.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>
#include <linux/ptrace.h>
#include "cluster_mailbox.h"
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "trace %d: %s errno=%d\n", __LINE__, #x, errno); exit(1); } } while (0)

int main(int argc, char **argv)
{
    CHECK(argc >= 2);
    pid_t pid = fork();
    CHECK(pid >= 0);
    if (!pid) {
        CHECK(ptrace(PTRACE_TRACEME, 0, 0, 0) == 0);
        CHECK(raise(SIGSTOP) == 0);
        execv(argv[1], argv + 1);
        CHECK(false);
    }
    int status, signal = 0;
    CHECK(waitpid(pid, &status, 0) == pid && WIFSTOPPED(status) && WSTOPSIG(status) == SIGSTOP);
    CHECK(ptrace(PTRACE_SETOPTIONS, pid, 0, PTRACE_O_TRACESYSGOOD | PTRACE_O_TRACEEXEC | PTRACE_O_EXITKILL) == 0);
    bool put = false;
    for (;;) {
        CHECK(ptrace(PTRACE_SYSCALL, pid, 0, signal) == 0);
        CHECK(waitpid(pid, &status, 0) == pid && WIFSTOPPED(status));
        signal = WSTOPSIG(status);
        if ((unsigned int)status >> 16 == PTRACE_EVENT_EXEC) { signal = 0; continue; }
        if (signal != (SIGTRAP | 0x80)) continue;
        signal = 0;
        struct ptrace_syscall_info info;
        CHECK(ptrace(PTRACE_GET_SYSCALL_INFO, pid, sizeof(info), &info) > 0);
        if (info.op == PTRACE_SYSCALL_INFO_ENTRY) {
            put = info.entry.nr == SYS_ioctl && info.entry.args[1] == TIDEFS_CLUSTER_PUT;
        } else if (info.op == PTRACE_SYSCALL_INFO_EXIT && put) {
            CHECK(!info.exit.is_error && info.exit.rval == 0);
            break;
        }
    }
    int mark = open("/staged", O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    CHECK(mark >= 0 && close(mark) == 0);
    for (unsigned int i = 0; access("/resume", F_OK) != 0; ++i) {
        CHECK(errno == ENOENT && i < 1200);
        usleep(10000);
    }
    CHECK(ptrace(PTRACE_DETACH, pid, 0, 0) == 0);
    CHECK(waitpid(pid, &status, 0) == pid && WIFEXITED(status));
    return WEXITSTATUS(status);
}
