/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

/* Guest PID 1 runs this only against its disposable two-file mount. */
enum operation { WRITE_OPEN, TRUNCATE_FILE, CREATE_FILE, RENAME_FILE, UNLINK_FILE };
static const enum operation attempts[] =
#include "probe-ro-attempts.inc"
;
_Static_assert(EROFS == 30, "Linux EROFS differs from the checked model");

static int attempt(enum operation op)
{
    const char *file = "/mnt/other", *absent = "/mnt/absent", *name;
    int rc;
    errno = 0;
    switch (op) {
    case WRITE_OPEN: name = "open for writing"; rc = open(file, O_WRONLY); break;
    case TRUNCATE_FILE: name = "truncate"; rc = truncate(file, 0); break;
    case CREATE_FILE: name = "exclusive create"; rc = open(absent, O_WRONLY | O_CREAT | O_EXCL, 0600); break;
    case RENAME_FILE: name = "rename"; rc = rename(file, absent); break;
    case UNLINK_FILE: name = "unlink"; rc = unlink(file); break;
    default: return 1;
    }
    const int actual = errno, expected = EROFS;
    if (rc >= 0 && (op == WRITE_OPEN || op == CREATE_FILE)) close(rc);
    if (
#include "probe-ro-refused.inc"
    ) return 0;
    fprintf(stderr, "%s on read-only fixture: rc=%d errno=%d, expected -1/EROFS\n", name, rc, actual);
    return 1;
}

int main(void)
{
    for (size_t i = 0; i < sizeof attempts / sizeof attempts[0]; ++i)
        if (attempt(attempts[i])) return 1;
    return 0;
}
