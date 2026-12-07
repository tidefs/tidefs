/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#ifndef TIDEFS_XFSTESTS_FIEMAP_CLASS_H
#define TIDEFS_XFSTESTS_FIEMAP_CLASS_H
#include "fiemap_one.h"

enum block_kind { DATA, HOLE, UNWRITTEN };

/* Check logical coverage, not physical addresses. UNKNOWN describes the
 * location; DELALLOC means allocation itself is still pending. */
static int check_fiemap_class(int fd, uint64_t start, uint64_t end, enum block_kind want)
{
    for (uint64_t pos = start; pos < end;) {
        struct fiemap_extent e;
        int n = fiemap_one(fd, pos, end-pos, &e);
        if (n < 0) return 2;
        if (!n) return want != HOLE;
        uint64_t next = e.fe_logical + e.fe_length;
        if (next <= pos || e.fe_logical >= end ||
            (e.fe_flags & FIEMAP_EXTENT_DELALLOC)) return 2;
        if (want == HOLE || e.fe_logical > pos ||
            !!(e.fe_flags & FIEMAP_EXTENT_UNWRITTEN) != (want == UNWRITTEN)) return 1;
        pos = next;
    }
    return 0;
}
#endif
