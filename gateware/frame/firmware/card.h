// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#ifndef TIDEFS_CARD_H
#define TIDEFS_CARD_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

// One full-word Wishbone Classic transaction. Return REFUSED only for
// definite ERR termination. A missing reply may hide a successful write.
enum tidefs_result {
    TIDEFS_ACK, TIDEFS_REFUSED, TIDEFS_UNCERTAIN, TIDEFS_BAD_GRANT, TIDEFS_BAD_STATE
};

struct tidefs_bus {
    void *context;
    enum tidefs_result (*transfer)(void *, bool write, unsigned word, uint32_t data, uint32_t *reply);
    // Change the selected link permissions in one register write.
    // Permission alone cannot raise physical link status.
    void (*enable)(void *, unsigned mask, bool allow);
};

struct tidefs_port {
    uint64_t dma_base, dma_limit;
    uint64_t card_mac, owner_mac; // First wire octet in the low byte.
    uint64_t attachment;
    uint32_t timeout;
};

struct tidefs_map {
    uint32_t region;
    struct tidefs_port block, file;
    uint8_t tag[36];
};

// A complete record from a private manager stream. No native alignment.
enum tidefs_block_mode { TIDEFS_BLOCK_RW, TIDEFS_BLOCK_RO, TIDEFS_BLOCK_QUORUM };
struct tidefs_grant {
    uint8_t generation[8], sectors[8], serial[20], block_mode, session[8], key[32];
};

// Serialize all calls. Exclude guest access to the selected function through
// admission. On any failure keep it isolated; do not infer rollback.
enum tidefs_result tidefs_boot(const struct tidefs_bus *, const struct tidefs_map *,
                               const struct tidefs_grant *block, const struct tidefs_grant *file);
// After function reset, before handing back to the old owner.
// Detach is not evidence of clean handback. Use the clean form for a receipt.
enum tidefs_result tidefs_retire(const struct tidefs_bus *, bool files, unsigned attempts);
enum tidefs_result tidefs_clean_retire(const struct tidefs_bus *, bool files, unsigned attempts);
// Only after positive retirement and manager handback. Use the actual prior grant.
enum tidefs_result tidefs_rebind(const struct tidefs_bus *, bool files,
                                 const struct tidefs_grant *prior, const struct tidefs_grant *next);
// Both retired; leave both links disabled unless both successors are confirmed.
enum tidefs_result tidefs_rebind_pair(const struct tidefs_bus *, const struct tidefs_grant prior[2],
                                      const struct tidefs_grant next[2]);

#ifdef __cplusplus
}
#endif
#endif
