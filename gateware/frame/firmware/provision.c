// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#include "provision.h"

// Header: TFS1, 8-byte opaque request tag, opcode. Payload and reply use
// an IEEE CRC-32 (little-endian). No command is issued on a partial frame.
enum { HEADER = 13, MAP = 128, GRANT = 77, BOOT = 1, RETIRE_BLOCK = 2, RETIRE_FILE = 3 };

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

bool tidefs_provision_once(struct tidefs_provision *p)
{
    uint8_t frame[HEADER + MAP + 2*GRANT + 4];
    if (!take(p, frame, HEADER) || frame[0] != 'T' || frame[1] != 'F' ||
        frame[2] != 'S' || frame[3] != '1') return false;
    unsigned op = frame[12], size = HEADER;
    if (op == BOOT && !p->booted)
        size += MAP + 2*GRANT;
    else if (!p->booted || (op != RETIRE_BLOCK && op != RETIRE_FILE) || p->retired[op == RETIRE_FILE])
        return false;
    if (!take(p, frame + HEADER, size + 4 - HEADER)) return false;
    const uint8_t *checksum = frame + size;
    if (crc32(frame, size) != le(&checksum, 4)) return false;

    enum tidefs_result rc;
    if (op == BOOT) {
        const uint8_t *raw = frame + HEADER;
        struct tidefs_map map;
        map.region = le(&raw, 4);
        map.block = port(&raw);
        map.file = port(&raw);
        for (unsigned i = 0; i < sizeof map.tag; ++i) map.tag[i] = *raw++;
        struct tidefs_grant grants[2];
        uint8_t *bytes = (uint8_t *)grants;
        for (unsigned i = 0; i < sizeof grants; ++i) bytes[i] = *raw++;
        rc = tidefs_boot(p->bus, &map, grants, grants + 1);
        p->booted = rc == TIDEFS_ACK;
        for (unsigned i = 0; i < sizeof grants; ++i) ((volatile uint8_t *)grants)[i] = 0;
    } else {
        bool files = op == RETIRE_FILE;
        rc = tidefs_retire(p->bus, files, 4096);
        p->retired[files] = rc == TIDEFS_ACK;
    }
    for (unsigned i = HEADER; i < size; ++i) ((volatile uint8_t *)frame)[i] = 0;
    frame[HEADER] = rc;
    uint32_t crc = crc32(frame, HEADER + 1);
    for (unsigned i = 0; i < 4; ++i) frame[HEADER + 1 + i] = crc >> (8*i);
    return p->reply(p->context, frame, HEADER + 5) && rc == TIDEFS_ACK;
}
