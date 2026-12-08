/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <errno.h>
#include <linux/fs.h>
#include <sys/ioctl.h>

#include <caml/mlvalues.h>

CAMLprim value tidefs_flags_get(value fd)
{
    int flags = 0;
    if (ioctl(Int_val(fd), FS_IOC_GETFLAGS, &flags) < 0)
        return Val_int(-errno);
    return Val_int(flags);
}

CAMLprim value tidefs_flags_set(value fd, value bits)
{
    int flags = Int_val(bits);
    if (ioctl(Int_val(fd), FS_IOC_SETFLAGS, &flags) < 0)
        return Val_int(-errno);
    return Val_int(0);
}
