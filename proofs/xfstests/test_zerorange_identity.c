/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _FILE_OFFSET_BITS 64
#include <stdint.h>
#include "zerorange_identity.h"

int main(void)
{
	struct stat held = {0}, named = {0};
	held.st_ino = named.st_ino = 47;
	if (!same_file_id(&held, &named))
		return 1;
	named.st_dev = 1;
	if (same_file_id(&held, &named))
		return 1;
	/* On the supported 64-bit targets these collide as tagged OCaml ints. */
	named.st_dev = held.st_dev;
	named.st_ino = UINT64_C(0x800000000000002f);
	return same_file_id(&held, &named);
}
