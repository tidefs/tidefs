/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <linux/limits.h>
#include <sys/stat.h>
#include <sys/xattr.h>

#include <caml/alloc.h>
#include <caml/mlvalues.h>
#include <caml/unixsupport.h>
#include <caml/version.h>

#if OCAML_VERSION_MAJOR < 5
#define caml_uerror uerror
#endif

CAMLprim value tidefs_fsetxattr(value fd, value name, value payload, value flags)
{
    if (fsetxattr(Int_val(fd), String_val(name), String_val(payload),
                  caml_string_length(payload), Int_val(flags)) < 0)
        caml_uerror("fsetxattr", name);
    return Val_unit;
}

CAMLprim value tidefs_fremovexattr(value fd, value name)
{
    if (fremovexattr(Int_val(fd), String_val(name)) < 0)
        caml_uerror("fremovexattr", name);
    return Val_unit;
}

/* The Linux syscall limits both values and name lists to 64 KiB. Read the
 * complete result once; a truncated or failed buffer is never a snapshot. */
CAMLprim value tidefs_fgetxattr(value fd, value name)
{
    char buf[XATTR_SIZE_MAX];
    const ssize_t len = fgetxattr(Int_val(fd), String_val(name), buf, sizeof(buf));
    if (len < 0)
        caml_uerror("fgetxattr", name);
    return caml_alloc_initialized_string(len, buf);
}

CAMLprim value tidefs_flistxattr(value fd)
{
    char buf[XATTR_LIST_MAX];
    const ssize_t len = flistxattr(Int_val(fd), buf, sizeof(buf));
    if (len < 0)
        caml_uerror("flistxattr", Nothing);
    return caml_alloc_initialized_string(len, buf);
}

CAMLprim value tidefs_xattr_missing(value unit)
{
    (void) unit;
    return Val_int(ENODATA);
}

CAMLprim value tidefs_xattr_replacement_size(value fd)
{
    struct stat st;
    if (fstat(Int_val(fd), &st) < 0)
        caml_uerror("fstat", Nothing);
    if (st.st_blksize < 2)
        return Val_int(0);
    const long max = XATTR_SIZE_MAX;
    /* Beyond twice the limit the capped result is already fixed. */
    const long blocks = st.st_blksize < 2 * max ? st.st_blksize : 2 * max;
    const long size = blocks * 3 / 4;
    return Val_int(size < max ? size : max);
}
