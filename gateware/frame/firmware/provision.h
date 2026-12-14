// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#ifndef TIDEFS_PROVISION_H
#define TIDEFS_PROVISION_H

#include "card.h"

#ifdef __cplusplus
extern "C" {
#endif

// Run one complete request. read_byte returns -1 on disconnect. An invalid
// frame or a failed lifecycle operation stops the connection; do not retry.
struct tidefs_provision {
    const struct tidefs_bus *bus;
    void *context;
    int (*read_byte)(void *);
    bool (*reply)(void *, const uint8_t *, unsigned);
    bool booted, retired[2];
    struct tidefs_grant active[2];
};
bool tidefs_provision_once(struct tidefs_provision *);
void tidefs_provision_forget(struct tidefs_provision *);

#ifdef __cplusplus
}
#endif
#endif
