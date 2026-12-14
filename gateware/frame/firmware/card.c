// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#include "card.h"

_Static_assert(sizeof(struct tidefs_grant) == 77, "wrong manager record layout");

enum { STATUS = 31, LOCKED = 1, BOUND = 2, FENCED = 8, QUARANTINE = 32, ONLINE = 128 };

static uint32_t word(const uint8_t *p)
{
    return p[0] | (uint32_t)p[1] << 8 | (uint32_t)p[2] << 16 | (uint32_t)p[3] << 24;
}

static enum tidefs_result put(const struct tidefs_bus *bus, unsigned at, uint32_t data)
{
    uint32_t unused;
    return bus->transfer(bus->context, true, at, data, &unused);
}

// Do not issue another bus cycle after an ambiguous termination.
#define CHECK(expr) do { enum tidefs_result rc = (expr); if (rc != TIDEFS_ACK) return rc; } while (0)

static enum tidefs_result pair(const struct tidefs_bus *bus, unsigned at, uint64_t data)
{
    CHECK(put(bus, at, (uint32_t)data));
    return put(bus, at + 1, data >> 32);
}

static enum tidefs_result words(const struct tidefs_bus *bus, unsigned at,
                                 const uint8_t *p, unsigned count)
{
    for (unsigned i = 0; i < count; ++i)
        CHECK(put(bus, at + i, word(p + 4*i)));
    return TIDEFS_ACK;
}

static enum tidefs_result expect(const struct tidefs_bus *bus, unsigned at,
                                  uint32_t mask, uint32_t expected)
{
    uint32_t seen;
    CHECK(bus->transfer(bus->context, false, at, 0, &seen));
    return (seen & mask) == expected ? TIDEFS_ACK : TIDEFS_BAD_STATE;
}

static enum tidefs_result link(const struct tidefs_bus *bus, unsigned at,
                                const struct tidefs_port *p)
{
    CHECK(pair(bus, at, p->card_mac));
    CHECK(pair(bus, at + 2, p->owner_mac));
    CHECK(pair(bus, at + 4, p->attachment));
    return put(bus, at + 6, p->timeout);
}

static enum tidefs_result install(const struct tidefs_bus *bus, bool files,
                                   const struct tidefs_grant *g)
{
    unsigned start = files ? 48 : 32;
    if (files) {
        // FUSE policy is enforced at the owner; no block geometry or mode.
        for (unsigned i = 0; i < sizeof g->sectors; ++i)
            if (g->sectors[i]) return TIDEFS_BAD_GRANT;
        for (unsigned i = 0; i < sizeof g->serial; ++i)
            if (g->serial[i]) return TIDEFS_BAD_GRANT;
        if (g->block_mode != TIDEFS_BLOCK_RW) return TIDEFS_BAD_GRANT;
    } else if (g->block_mode > TIDEFS_BLOCK_QUORUM) {
        return TIDEFS_BAD_GRANT;
    }
    CHECK(words(bus, start, g->session, 2));
    CHECK(words(bus, start + 2, g->generation, 2));
    CHECK(words(bus, start + 4, g->key, 8));
    if (!files) CHECK(words(bus, 44, g->sectors, 2));
    CHECK(put(bus, files ? 60 : 46, 1 + g->block_mode));
    CHECK(expect(bus, start + 14, UINT32_MAX, word(g->generation)));
    CHECK(expect(bus, start + 15, UINT32_MAX, word(g->generation + 4)));
    return expect(bus, STATUS, LOCKED | ((BOUND | FENCED | QUARANTINE | ONLINE) << files),
                  LOCKED | (BOUND << files));
}

enum tidefs_result tidefs_boot(const struct tidefs_bus *bus, const struct tidefs_map *map,
                               const struct tidefs_grant *block, const struct tidefs_grant *file)
{
    bus->enable(bus->context, 3, false);
    CHECK(expect(bus, STATUS, UINT32_MAX, 0));
    CHECK(put(bus, STATUS, 0)); // Abort any interrupted sequence before word zero.
    CHECK(put(bus, 0, map->region));
    CHECK(words(bus, 1, block->sectors, 2));
    CHECK(words(bus, 3, block->serial, 5));
    CHECK(pair(bus, 8, map->block.dma_base));
    CHECK(pair(bus, 10, map->block.dma_limit));
    CHECK(pair(bus, 12, map->file.dma_base));
    CHECK(pair(bus, 14, map->file.dma_limit));
    CHECK(link(bus, 16, &map->block));
    CHECK(link(bus, 23, &map->file));
    CHECK(words(bus, 64, map->tag, 9));
    CHECK(put(bus, 30, 1));
    CHECK(install(bus, false, block));
    CHECK(install(bus, true, file));
    CHECK(expect(bus, STATUS, UINT32_MAX, LOCKED | BOUND | (BOUND << 1)));
    bus->enable(bus->context, 3, true);
    return TIDEFS_ACK;
}

static enum tidefs_result retire(const struct tidefs_bus *bus, bool files,
                                 unsigned attempts, bool clean)
{
    bus->enable(bus->context, 1u << files, false);
    // Filesystem reset fences even a completed mount; its owner must
    // independently observe DESTROY and drained lanes before handback.
    // A block reset preserves the actual exchange fence.
    unsigned mask = LOCKED | ((BOUND | QUARANTINE | ONLINE) << files);
    if (clean && !files) mask |= FENCED;
    CHECK(expect(bus, STATUS, mask, LOCKED | (BOUND << files)));
    // Status zero can still be draining. Only a definite refusal leaves
    // the old binding intact and permits another retirement attempt.
    while (attempts--) {
        enum tidefs_result rc = put(bus, files ? 61 : 47, 1);
        if (rc == TIDEFS_REFUSED) continue;
        if (rc != TIDEFS_ACK) return rc;
        return expect(bus, STATUS, mask, LOCKED);
    }
    return TIDEFS_REFUSED;
}

enum tidefs_result tidefs_retire(const struct tidefs_bus *bus, bool files, unsigned attempts)
{
    return retire(bus, files, attempts, false);
}

enum tidefs_result tidefs_clean_retire(const struct tidefs_bus *bus, bool files, unsigned attempts)
{
    return retire(bus, files, attempts, true);
}

static uint64_t counter(const uint8_t bytes[8])
{
    return word(bytes) | (uint64_t)word(bytes + 4) << 32;
}

static enum tidefs_result successor(bool files, const struct tidefs_grant *prior,
                                    const struct tidefs_grant *next)
{
    uint64_t session = counter(prior->session);
    if (session == UINT64_MAX || counter(next->session) != session + 1 ||
        counter(next->generation) < counter(prior->generation)) return TIDEFS_BAD_GRANT;
    if (!files)
        for (unsigned i = 0; i < sizeof next->serial; ++i)
            if (prior->serial[i] != next->serial[i]) return TIDEFS_BAD_GRANT;
    uint32_t different = 0;
    for (unsigned i = 0; i < sizeof next->key; ++i)
        different |= prior->key[i] ^ next->key[i];
    return different ? TIDEFS_ACK : TIDEFS_BAD_GRANT;
}

enum tidefs_result tidefs_rebind(const struct tidefs_bus *bus, bool files,
                                 const struct tidefs_grant *prior, const struct tidefs_grant *next)
{
    CHECK(expect(bus, STATUS, LOCKED | ((BOUND | QUARANTINE | ONLINE) << files), LOCKED));
    CHECK(successor(files, prior, next));
    CHECK(put(bus, STATUS, 0));
    CHECK(install(bus, files, next));
    bus->enable(bus->context, 1u << files, true);
    return TIDEFS_ACK;
}

enum tidefs_result tidefs_rebind_pair(const struct tidefs_bus *bus, const struct tidefs_grant prior[2],
                                      const struct tidefs_grant next[2])
{
    unsigned mask = LOCKED | BOUND | (BOUND << 1) | QUARANTINE | (QUARANTINE << 1) |
                    ONLINE | (ONLINE << 1);
    CHECK(expect(bus, STATUS, mask, LOCKED));
    CHECK(successor(false, &prior[0], &next[0]));
    CHECK(successor(true, &prior[1], &next[1]));
    if (counter(next[0].generation) != counter(next[1].generation)) return TIDEFS_BAD_GRANT;
    CHECK(put(bus, STATUS, 0));
    CHECK(install(bus, false, &next[0]));
    CHECK(install(bus, true, &next[1]));
    CHECK(expect(bus, STATUS, UINT32_MAX, LOCKED | BOUND | (BOUND << 1)));
    bus->enable(bus->context, 3, true);
    return TIDEFS_ACK;
}
