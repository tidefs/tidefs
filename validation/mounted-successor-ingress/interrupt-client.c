// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Private carrier test: do not restart the signalled pwrite. */
#define _POSIX_C_SOURCE 200809L
#include <signal.h>
#include <stdlib.h>
#include <unistd.h>

static void interrupt_client(int signo)
{
    (void)signo;
}

__attribute__((constructor)) static void install_handler(void)
{
    if (!getenv("TIDEFS_PARK_DIR"))
        return;
    struct sigaction action = { .sa_handler = interrupt_client };
    if (sigemptyset(&action.sa_mask) || sigaction(SIGUSR1, &action, NULL) ||
        setenv("TIDEFS_TEST_INTERRUPT_HANDLER", "armed", 1))
        _exit(73);
}
