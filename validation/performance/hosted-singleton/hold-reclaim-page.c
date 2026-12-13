// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Private Linux carrier test. Hold exact preads on the disposable member. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

static void interrupt_fsync(int signo)
{
    (void)signo;
}

/* Catch the targeted signal without restarting the client syscall. */
__attribute__((constructor)) static void install_interrupt_handler(void)
{
    if (!getenv("TIDEFS_TEST_RECLAIM_HOLD"))
        return;
    struct sigaction action = { .sa_handler = interrupt_fsync };
    if (sigemptyset(&action.sa_mask) || sigaction(SIGUSR1, &action, NULL))
        _exit(73);
}

static void hold_read(int fd, off64_t offset, const char *suffix)
{
    const char *area = getenv("TIDEFS_TEST_RECLAIM_HOLD");
    char member[PATH_MAX], armed[PATH_MAX], held[PATH_MAX], release[PATH_MAX];
    struct stat expected, actual;
    long long quoted;

    if (!area || offset < 0 ||
        (size_t)snprintf(member, sizeof member, "%s/member.img", area) >= sizeof member ||
        (size_t)snprintf(armed, sizeof armed, "%s/armed%s", area, suffix) >= sizeof armed ||
        (size_t)snprintf(held, sizeof held, "%s/held%s", area, suffix) >= sizeof held ||
        (size_t)snprintf(release, sizeof release, "%s/release%s", area, suffix) >= sizeof release)
        return;
    if (access(armed, F_OK) || stat(member, &expected) || fstat(fd, &actual) ||
        !S_ISREG(actual.st_mode) || actual.st_dev != expected.st_dev || actual.st_ino != expected.st_ino)
        return;
    FILE *marker = fopen(armed, "r");
    if (!marker)
        return;
    int count = fscanf(marker, "%lld", &quoted);
    fclose(marker);
    if (count != 1 || quoted != offset || unlink(armed))
        return;
    int signal = open(held, O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (signal < 0)
        _exit(70);
    close(signal);
    for (int tick = 0; tick < 2000; ++tick) {
        if (access(release, F_OK) == 0)
            return;
        usleep(10000);
    }
    _exit(71);
}

ssize_t pread64(int fd, void *buffer, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real)
        _exit(72);
    hold_read(fd, offset, "");
    hold_read(fd, offset, "-direct");
    return real(fd, buffer, count, offset);
}
