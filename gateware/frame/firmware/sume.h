// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#ifndef TIDEFS_SUME_H
#define TIDEFS_SUME_H

#include "card.h"

// Pass this to tidefs_boot, tidefs_rebind and tidefs_retire from the
// trusted management application. Serialize all access to its CSRs.
extern const struct tidefs_bus tidefs_sume_bus;

#endif
