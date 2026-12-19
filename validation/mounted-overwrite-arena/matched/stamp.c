/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <inttypes.h>
#include <stdio.h>
#include <time.h>
int main(int argc, char **argv)
{
    struct timespec ts;
    if (argc != 2 || clock_gettime(CLOCK_MONOTONIC, &ts)) return 1;
    printf("BENCH-SETTLE-%s %" PRIu64 "\n", argv[1], (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec);
    return 0;
}
