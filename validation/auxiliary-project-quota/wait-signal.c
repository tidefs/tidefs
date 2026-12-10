// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Give this test process a harmless caught signal without SA_RESTART.
#include <signal.h>
#include <unistd.h>

static void interrupt_wait(int sig)
{
    (void)sig;
}

__attribute__((constructor)) static void install_wait_signal(void)
{
    struct sigaction action = { .sa_handler = interrupt_wait };
    if (sigemptyset(&action.sa_mask) || sigaction(SIGUSR2, &action, NULL))
        _exit(80);
}
