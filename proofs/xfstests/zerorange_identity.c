/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _FILE_OFFSET_BITS 64
#include "zerorange_identity.h"
#include <errno.h>
#include <caml/fail.h>
#include <caml/memory.h>
#include <caml/unixsupport.h>
#include <caml/version.h>

/* Unix renamed the errno-raising helper in OCaml 5.0. */
#if OCAML_VERSION_MAJOR < 5
#define caml_uerror uerror
#endif

CAMLprim value tidefs_zerorange_name_state(value fd, value path)
{
	CAMLparam2(fd, path);
	struct stat held, named;
	caml_unix_check_path(path, "lstat");
	if (fstat(Int_val(fd), &held) < 0)
		caml_uerror("fstat", Nothing);
	if (!S_ISREG(held.st_mode))
		caml_failwith("expected a held regular file");
	if (lstat(String_val(path), &named) < 0) {
		if (errno != ENOENT)
			caml_uerror("lstat", path);
		CAMLreturn(Val_int(1)); /* Missing_path */
	}
	if (!S_ISREG(named.st_mode))
		CAMLreturn(Val_int(2)); /* Nonregular_path */
	if (!same_file_id(&held, &named))
		caml_failwith("file changed during capture");
	CAMLreturn(Val_int(0)); /* Same_file */
}
