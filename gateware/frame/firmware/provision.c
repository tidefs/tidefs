// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#include "provision.h"

// Header: TFS1, 8-byte opaque request tag, opcode. Payload and reply use
// an IEEE CRC-32 (little-endian). No command is issued on a partial frame.
enum { HEADER = 13, MAP = 128, GRANT = 77, BOOT = 1,
       RETIRE_BLOCK = 2, RETIRE_FILE = 3, REBIND_BLOCK = 4, REBIND_FILE = 5, REBIND_PAIR = 6 };

static uint32_t crc32(const uint8_t *p, unsigned n)
{
    uint32_t crc = UINT32_MAX;
    while (n--) {
        crc ^= *p++;
        for (unsigned i = 0; i < 8; ++i)
            crc = (crc >> 1) ^ (crc & 1 ? UINT32_C(0xedb88320) : 0);
    }
    return ~crc;
}

static bool take(struct tidefs_provision *p, uint8_t *dst, unsigned n)
{
    while (n--) {
        int v = p->read_byte(p->context);
        if (v < 0) return false;
        *dst++ = (uint8_t)v;
    }
    return true;
}

static uint64_t le(const uint8_t **raw, unsigned n)
{
    uint64_t value = 0;
    for (unsigned i = 0; i < n; ++i)
        value |= (uint64_t)*(*raw)++ << (8*i);
    return value;
}

static struct tidefs_port port(const uint8_t **raw)
{
    struct tidefs_port result;
    result.dma_base = le(raw, 8);
    result.dma_limit = le(raw, 8);
    result.card_mac = le(raw, 8);
    result.owner_mac = le(raw, 8);
    result.attachment = le(raw, 8);
    result.timeout = le(raw, 4);
    return result;
}

static void clear(void *buffer, unsigned size)
{
    volatile uint8_t *p = buffer;
    while (size--) *p++ = 0;
}

void tidefs_provision_forget(struct tidefs_provision *p)
{
    clear(p->active, sizeof p->active);
    p->booted = p->retired[0] = p->retired[1] = false;
}

static void grant(struct tidefs_grant *g, const uint8_t **raw)
{
    uint8_t *bytes = (uint8_t *)g;
    for (unsigned i = 0; i < sizeof *g; ++i) bytes[i] = *(*raw)++;
}

bool tidefs_provision_once(struct tidefs_provision *p)
{
    uint8_t frame[HEADER + MAP + 2*GRANT + 4];
    if (!take(p, frame, HEADER) || frame[0] != 'T' || frame[1] != 'F' ||
        frame[2] != 'S' || frame[3] != '1') goto stop;
    unsigned op = frame[12], size = HEADER;
    bool files = op == RETIRE_FILE || op == REBIND_FILE;
    bool rebind = op == REBIND_BLOCK || op == REBIND_FILE;
    if (op == BOOT && !p->booted)
        size += MAP + 2*GRANT;
    else if (!p->booted)
        goto stop;
    else if (op == REBIND_PAIR && p->retired[0] && p->retired[1])
        size += 2*(8 + GRANT);
    else if (rebind && p->retired[files])
        size += 8 + GRANT;
    else if ((op != RETIRE_BLOCK && op != RETIRE_FILE) || p->retired[files])
        goto stop;
    if (!take(p, frame + HEADER, size + 4 - HEADER)) goto stop;
    const uint8_t *checksum = frame + size;
    if (crc32(frame, size) != le(&checksum, 4)) goto stop;

    const uint8_t *raw = frame + HEADER;
    enum tidefs_result rc;
    if (op == BOOT) {
        struct tidefs_map map;
        map.region = le(&raw, 4);
        map.block = port(&raw);
        map.file = port(&raw);
        for (unsigned i = 0; i < sizeof map.tag; ++i) map.tag[i] = *raw++;
        grant(&p->active[0], &raw);
        grant(&p->active[1], &raw);
        rc = tidefs_boot(p->bus, &map, p->active, p->active + 1);
        p->booted = rc == TIDEFS_ACK;
    } else if (op == REBIND_PAIR) {
        struct tidefs_grant next[2];
        bool exact = true;
        for (unsigned i = 0; i < 2; ++i) {
            uint64_t expected = le(&raw, 8);
            const uint8_t *session = p->active[i].session;
            exact &= expected == le(&session, 8);
            grant(&next[i], &raw);
        }
        rc = exact ? tidefs_rebind_pair(p->bus, p->active, next) : TIDEFS_BAD_GRANT;
        if (rc == TIDEFS_ACK) {
            for (unsigned i = 0; i < 2; ++i) {
                p->active[i] = next[i];
                p->retired[i] = false;
            }
        }
        clear(next, sizeof next);
    } else if (rebind) {
        struct tidefs_grant next, *prior = &p->active[files];
        const uint8_t *session = prior->session;
        uint64_t expected = le(&raw, 8);
        grant(&next, &raw);
        rc = expected == le(&session, 8) ? tidefs_rebind(p->bus, files, prior, &next) : TIDEFS_BAD_GRANT;
        if (rc == TIDEFS_ACK) {
            *prior = next;
            p->retired[files] = false;
        }
        clear(&next, sizeof next);
    } else {
        rc = tidefs_clean_retire(p->bus, files, 4096);
        p->retired[files] = rc == TIDEFS_ACK;
    }
    clear(frame + HEADER, size + 4 - HEADER);
    frame[HEADER] = rc;
    uint32_t crc = crc32(frame, HEADER + 1);
    for (unsigned i = 0; i < 4; ++i) frame[HEADER + 1 + i] = crc >> (8*i);
    if (p->reply(p->context, frame, HEADER + 5) && rc == TIDEFS_ACK) return true;
    // Keep the observed boot/retirement flags for the caller, but never
    // leave prior keys available after the command connection stops.
    clear(p->active, sizeof p->active);
    return false;
stop:
    clear(frame, sizeof frame);
    clear(p->active, sizeof p->active);
    return false;
}
