// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Test-only QEMU 8.2 x-pci-proxy-dev protocol, x86-64 native layout.
// See QEMU include/hw/remote/mpqemu-link.h and hw/remote/proxy.c.
#pragma once
#include <poll.h>
#include <sys/eventfd.h>
#include <sys/mman.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <unistd.h>

struct Completion {
    bool valid = false, function = false;
    unsigned tag = 0;
    uint8_t bytes[16]{};
    void drive(Card &c) const {
        c.cpl_valid = valid;
        if (!valid) return;
        c.cpl_function = function;
        c.cpl_tag = tag;
        memcpy(&c.cpl_data[0], bytes, 16);
    }
};

struct Endpoint {
    static constexpr unsigned first = 1 << 20, limit = 256 << 20;
    uint8_t config[256]{};
    bool function, asserted = false;
    int irq = -1, resample = -1;
    unsigned interrupts = 0, reads = 0, writes = 0, drains = 0;
    uint8_t *ram = nullptr;
    struct stat identity{};

    void put(int at, int n, uint32_t v) { memcpy(config + at, &v, n); }
    uint32_t get(int at, int n) const {
        uint32_t v = 0;
        memcpy(&v, config + at, n);
        return v;
    }
    void capability(int at, int next, int kind, int offset, int length) {
        config[at] = 9;
        config[at+1] = next;
        config[at+2] = kind == 2 || kind == 5 ? 20 : 16;
        config[at+3] = kind;
        put(at+8, 4, offset);
        put(at+12, 4, length);
    }
    explicit Endpoint(bool file) : function(file) {
        put(0, 2, 0x1af4);
        put(2, 2, file ? 0x105a : 0x1042);
        config[6] = 0x10; // PCI capabilities
        config[8] = 1;
        put(10, 2, file ? 0x0180 : 0x0100);
        config[14] = file ? 0 : 0x80;
        put(0x2c, 2, 0x1af4);
        put(0x2e, 2, file ? 0x105a : 0x1042);
        config[0x34] = 0x40;
        config[0x3d] = 1;
        capability(0x40, 0x50, 1, 0, 56);
        capability(0x50, 0x64, 2, 0x100, file ? 8 : 4);
        put(0x60, 4, 4); // notify multiplier
        capability(0x64, 0x74, 3, 0x200, 1);
        capability(0x74, 0x84, 4, 0x300, file ? 40 : 60);
        capability(0x84, 0, 5, 0, 0);
    }
    ~Endpoint() {
        if (ram) munmap(ram, limit-first);
        if (irq >= 0) close(irq);
        if (resample >= 0) close(resample);
    }
    void interrupt(bool level) {
        config[6] = 0x10 | (level ? 8 : 0);
        bool active = level && !(config[5] & 4);
        if (active && !asserted) {
            require(irq >= 0 && !eventfd_write(irq, 1), "INTx delivery");
            ++interrupts;
        }
        asserted = active;
    }
    void rearm() {
        eventfd_t n;
        require(!eventfd_read(resample, &n), "INTx resample");
        asserted = false;
    }

    // Only the contiguous high RAM of this fixed PC is available for DMA.
    // Ignore BIOS shadow/legacy holes. Even repeated notifications must
    // refer to exactly the same bytes of the same memfd.
    void memory(const uint64_t *map, int *fds, unsigned count) {
        bool found = false;
        for (unsigned i = 0; i < count; ++i) {
            uint64_t start = map[i], length = map[8+i], offset = map[16+i];
            if (start <= first && length >= limit-start && offset == start) {
                struct stat st{};
                require(!found && !fstat(fds[i], &st) && S_ISREG(st.st_mode) &&
                        st.st_size == limit, "unexpected RAM object");
                if (!ram) {
                    auto base = mmap(nullptr, limit-first, PROT_READ|PROT_WRITE,
                                     MAP_SHARED, fds[i], first);
                    require(base != MAP_FAILED, "guest RAM mapping");
                    ram = static_cast<uint8_t *>(base);
                    identity = st;
                }
                require(identity.st_ino == st.st_ino && identity.st_dev == st.st_dev,
                        "guest RAM reassigned");
                found = true;
            }
            close(fds[i]);
        }
        require(found, "missing fixed 256 MiB PC memory");
    }
    // One accepted decoded request. Writes become visible immediately in
    // this model. Only reads (including ordering reads) return a completion.
    Completion transfer(const Card &c) {
        if (!c.dma_valid || !c.dma_ready) return {};
        uint64_t at = c.dma_address;
        unsigned be = c.dma_be;
        require(c.dma_tag < 3 && (c.dma_tag != 0) == function, "wrong DMA context");
        require(ram && (config[4] & 4) && at >= first && at < limit, "DMA without grant");
        Completion result{!c.dma_write, function, c.dma_tag};
        if (!be) {
            require(!c.dma_write && !(at & 3) && at <= limit-4, "bad DMA drain");
            __atomic_thread_fence(__ATOMIC_SEQ_CST);
            ++drains;
            return result;
        }
        unsigned lane = __builtin_ctz(be), n = __builtin_popcount(be);
        require(!(at & 15) && at <= limit-16 && be == ((1u << n)-1) << lane,
                "non-contiguous DMA window");
        auto *p = ram + (at-first) + lane;
        if (c.dma_write) {
            ++writes;
            auto *bytes = reinterpret_cast<const uint8_t *>(&c.dma_data[0]) + lane;
            // Preserve a naturally aligned 16-bit release store as one store.
            if (n == 2 && !(lane & 1)) {
                uint16_t value;
                memcpy(&value, bytes, 2);
                __atomic_store_n(reinterpret_cast<uint16_t *>(p), value, __ATOMIC_RELEASE);
            } else memcpy(p, bytes, n);
        } else {
            ++reads;
            memset(result.bytes, 0xa5, 16);
            memcpy(result.bytes + lane, p, n);
            __atomic_thread_fence(__ATOMIC_ACQUIRE);
        }
        return result;
    }

    template<class Board>
    uint32_t cfg(Board &card, bool write, unsigned at, unsigned n, uint32_t value) {
        require((n == 1 || n == 2 || n == 4) && at <= 256-n && at % n == 0, "config width");
        if (at == 0x94 && !config[0x88] && get(0x90, 4) == n && get(0x8c, 4) < 4096)
            return card.bar(function, write, get(0x8c, 4), n, value);
        if (!write) return get(at, n);
        for (unsigned i = at; i < at+n; ++i) {
            if (i == 4 || i == 5 || i == 0x3c || (i >= 16 && i < 20) ||
                i == 0x88 || (i >= 0x8c && i < 0x94)) config[i] = value;
            value >>= 8;
        }
        put(16, 4, get(16, 4) & 0xfffff000); // one 4 KiB memory BAR
        return 0;
    }

    template<class Board>
    bool handle(int fd, Board &card) {
        enum { Memory, Return, ConfigWrite, ConfigRead, BarWrite, BarRead, Irq, Reset };
        uint64_t header[2]{}, body[24]{};
        alignas(cmsghdr) char control[CMSG_SPACE(8*sizeof(int))]{};
        iovec vec{header, sizeof header};
        msghdr msg{};
        msg.msg_iov = &vec; msg.msg_iovlen = 1;
        msg.msg_control = control; msg.msg_controllen = sizeof control;
        ssize_t got = recvmsg(fd, &msg, MSG_WAITALL | MSG_CMSG_CLOEXEC);
        if (!got) return false;
        require(got == sizeof header && !(msg.msg_flags & MSG_CTRUNC), "short proxy header");
        unsigned cmd = header[0]; // ignore native structure padding
        size_t size = header[1];
        require(size <= sizeof body && (!size || recv(fd, body, size, MSG_WAITALL) == ssize_t(size)),
                "short proxy message");
        if (cmd == Memory || cmd == Irq) {
            auto *c = CMSG_FIRSTHDR(&msg);
            require(c && c->cmsg_level == SOL_SOCKET && c->cmsg_type == SCM_RIGHTS &&
                    c->cmsg_len >= CMSG_LEN(0), "missing proxy descriptors");
            auto *fds = reinterpret_cast<int *>(CMSG_DATA(c));
            unsigned count = (c->cmsg_len-CMSG_LEN(0))/sizeof(int);
            require(count <= 8, "proxy descriptor limit");
            if (cmd == Memory) {
                require(size == sizeof body, "bad memory table");
                memory(body, fds, count);
            } else {
                require(!size && irq == -1 && count == 2, "bad IRQ assignment");
                irq = fds[0]; resample = fds[1];
            }
            return true; // these notices have no reply
        }
        uint64_t answer[] = {Return, 8, 0};
        if (cmd == ConfigWrite || cmd == ConfigRead) {
            require(size == 12, "bad configuration message");
            answer[2] = cfg(card, cmd == ConfigWrite, body[0], body[1], body[0] >> 32);
        } else if (cmd == BarWrite || cmd == BarRead) {
            uint64_t base = get(16, 4);
            require(size == 24 && (config[4] & 2) && (body[2] >> 32 & 255) == 1 &&
                    body[0] >= base && body[0]-base < 4096, "unmapped BAR");
            answer[2] = card.bar(function, cmd == BarWrite, body[0]-base, body[2], body[1]);
        } else {
            require(cmd == Reset && !size, "unexpected proxy message");
            card.reset(function);
            put(4, 2, 0);
        }
        require(send(fd, answer, sizeof answer, MSG_NOSIGNAL) == sizeof answer, "proxy response");
        return true;
    }
};
