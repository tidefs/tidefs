/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Independent projection of operation choice only, for the pinned 007 row. */
#include <stdio.h>
#include <stdlib.h>
int main(void) {
    const int unlink_max[] = {20, 33, 60}, create_max[] = {80, 66, 80};
    srandom(1);
    for (unsigned i = 0; i < 100000; ++i) {
        unsigned phase = (i / 100) % 3;
        int name = 1 + random() % 100, p = random() % 100;
        if (printf("%c nametest.%d\n", p <= unlink_max[phase] ? 'U' : p <= create_max[phase] ? 'C' : 'L', name) < 0) return 1;
    }
    return fflush(stdout) == EOF;
}
