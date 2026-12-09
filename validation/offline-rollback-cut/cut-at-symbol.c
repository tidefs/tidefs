/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <limits.h>
#include <signal.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ptrace.h>
#include <sys/types.h>
#include <sys/user.h>
#include <sys/wait.h>
#include <unistd.h>

extern char **environ;

static void fail(const char *what)
{
    perror(what);
    exit(2);
}

static uintptr_t load_bias(pid_t pid, const char *binary)
{
    char maps[64], line[PATH_MAX + 160];
    snprintf(maps, sizeof maps, "/proc/%ld/maps", (long)pid);
    FILE *f = fopen(maps, "r");
    if (!f) fail("open maps");
    while (fgets(line, sizeof line, f)) {
        unsigned long start, end, offset, inode;
        char perms[5], dev[32], path[PATH_MAX];
        int n = sscanf(line, "%lx-%lx %4s %lx %31s %lu %4095s",
                       &start, &end, perms, &offset, dev, &inode, path);
        if (n == 7 && !strcmp(path, binary)) {
            fclose(f);
            if (start < offset) {
                errno = ERANGE;
                fail("invalid load map");
            }
            return (uintptr_t)start - offset;
        }
    }
    fclose(f);
    errno = ENOENT;
    fail("binary load map");
    return 0;
}

static uintptr_t offset(const char *arg)
{
    char *end;
    errno = 0;
    unsigned long long value = strtoull(arg, &end, 16);
    if (errno || *end || !value) {
        errno = EINVAL;
        fail("symbol offset");
    }
    return (uintptr_t)value;
}

static long breakpoint(pid_t pid, uintptr_t target)
{
    errno = 0;
    long word = ptrace(PTRACE_PEEKTEXT, pid, (void *)target, NULL);
    if (word == -1 && errno) fail("peek breakpoint");
    if (ptrace(PTRACE_POKETEXT, pid, (void *)target,
               (void *)((word & ~0xffL) | 0xcc))) fail("install breakpoint");
    return word;
}

static void continue_child(pid_t pid, int sig)
{
    if (ptrace(PTRACE_CONT, pid, NULL, (void *)(uintptr_t)sig)) fail("continue child");
}

static void await_entry(pid_t pid, uintptr_t target, const char *name)
{
    if (!target) {
        errno = EINVAL;
        fail("entry point");
    }
    long word = breakpoint(pid, target);
    continue_child(pid, 0);
    for (;;) {
        int status;
        if (waitpid(pid, &status, 0) != pid) fail("wait breakpoint");
        if (WIFEXITED(status) || WIFSIGNALED(status)) {
            fprintf(stderr, "child ended before %s: status=%#x\n", name, status);
            exit(4);
        }
        if (!WIFSTOPPED(status)) continue;
        int sig = WSTOPSIG(status);
        if (sig == SIGTRAP) {
            struct user_regs_struct regs;
            if (ptrace(PTRACE_GETREGS, pid, NULL, &regs)) fail("get registers");
            if (regs.rip == target + 1) {
                if (ptrace(PTRACE_POKETEXT, pid, (void *)target, (void *)word))
                    fail("restore breakpoint");
                regs.rip = target;
                if (ptrace(PTRACE_SETREGS, pid, NULL, &regs)) fail("set registers");
                return;
            }
        }
        continue_child(pid, sig);
    }
}

int main(int argc, char **argv)
{
#if !defined(__x86_64__)
#error This breakpoint helper is x86-64 specific.
#endif
    if (argc < 7 || strcmp(argv[5], "--")) {
        fprintf(stderr, "usage: %s BINARY ARM_HEX|- CUT_HEX MARKER -- ARGV0 [ARGS...]\n", argv[0]);
        return 2;
    }
    char binary[PATH_MAX];
    if (!realpath(argv[1], binary)) fail("realpath binary");
    uintptr_t arm = strcmp(argv[2], "-") ? offset(argv[2]) : 0;
    uintptr_t cut = offset(argv[3]);
    if (arm == cut) {
        errno = EINVAL;
        fail("identical arm and cut points");
    }
    pid_t pid = fork();
    if (pid < 0) fail("fork");
    if (pid == 0) {
        if (ptrace(PTRACE_TRACEME, 0, NULL, NULL)) _exit(120);
        execve(binary, &argv[6], environ);
        _exit(121);
    }
    int status;
    if (waitpid(pid, &status, 0) != pid) fail("wait exec");
    if (!WIFSTOPPED(status) || WSTOPSIG(status) != SIGTRAP) {
        fprintf(stderr, "child did not stop at exec: status=%#x\n", status);
        return 3;
    }
    if (ptrace(PTRACE_SETOPTIONS, pid, NULL, (void *)(uintptr_t)PTRACE_O_EXITKILL))
        fail("ptrace options");
    uintptr_t bias = load_bias(pid, binary);
    if (arm) await_entry(pid, bias + arm, "arm boundary");
    await_entry(pid, bias + cut, argv[4]);
    if (kill(pid, SIGKILL)) fail("kill cut child");
    if (waitpid(pid, &status, 0) != pid) fail("join cut child");
    if (!WIFSIGNALED(status) || WTERMSIG(status) != SIGKILL) {
        fprintf(stderr, "cut child did not die by SIGKILL: status=%#x\n", status);
        return 5;
    }
    fprintf(stderr, "CUT %s pid=%ld address=%#lx\n", argv[4], (long)pid,
            (unsigned long)(bias + cut));
    return 0;
}
