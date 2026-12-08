/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#include <caml/mlvalues.h>

CAMLprim value tidefs_observe_rename(value src, value dst, value mode)
{
    const long result = syscall(SYS_renameat2, AT_FDCWD, String_val(src),
                                AT_FDCWD, String_val(dst), (unsigned int) Int_val(mode));
    if (result == 0)
        return Val_int(0);

    switch (errno) {
    case ENOENT:    return Val_int(1);
    case EEXIST:    return Val_int(2);
    case EISDIR:    return Val_int(3);
    case ENOTDIR:   return Val_int(4);
    case ENOTEMPTY: return Val_int(5);
    default:        return Val_int(-errno);
    }
}

CAMLprim value tidefs_whiteout_device(value path)
{
    struct stat s;
    if (lstat(String_val(path), &s) || !S_ISCHR(s.st_mode))
        return Val_int(-1);
    return Val_int(s.st_rdev == 0 ? 0 : 1);
}
