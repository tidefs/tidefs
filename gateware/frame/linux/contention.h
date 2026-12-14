// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Drive the same BAR and DMA interface as Linux. Cancel during staging
// or cut the link with stalled MACs. No peer or second DDR model needed.
#pragma once

static void configure(Board &b, bool file, unsigned epoch, unsigned extra = 0) {
    auto wr = [&](unsigned at, unsigned n, unsigned value) { b.bar(file, true, at, n, value); };
    wr(20, 1, 1); wr(20, 1, 3);
    wr(12, 4, file ? 0 : b.net.read_only ? 0x26 : 6 | extra);
    wr(8, 4, 1); wr(12, 4, 19); wr(20, 1, 11);
    for (unsigned q = 0; q <= unsigned(file); ++q) {
        constexpr unsigned bytes = 8192;
        unsigned offset = q * 16384, base = Endpoint::first + offset;
        auto *ram = (file ? b.fs : b.block).ram + offset;
        memset(ram, 0, 16384);
        auto put = [&](unsigned at, unsigned value) { memcpy(ram + at, &value, 4); };
        put(256, 1u << 16); // available index 1, head 0
        put(0, base + 4096);
        if (!file) {
            put(8, 4112); put(12, 0x10001); put(16, base + 8208);
            put(24, 4096); put(28, 0x20001); put(32, base + 2048);
            put(40, 1); put(44, 2);
        } else {
            put(8, bytes);
            if (q) {
                put(12, 0x10001); put(16, base + 2048); put(24, 16); put(28, 2);
            }
        }
        for (unsigned i = 0; i < bytes; ++i)
            ram[4096 + (file ? 0 : 16) + i] = 37*i + (i >> 8) + 71*(file+q) + 23*epoch;
        if (file) {
            put(4096, bytes); put(4100, q ? 16 : 42); put(4104, epoch + 1);
        } else put(4096, 1); // block OUT, sector 0
        wr(22, 2, q); wr(24, 2, 8);
        wr(32, 4, base); wr(40, 4, base + 256); wr(48, 4, base + 512); wr(28, 2, 1);
    }
    wr(20, 1, 15);
    require(b.bar(file, false, 20, 1, 0) == 15, "stress driver admission");
}

// A stalled MAC is not a lost reply. Stall longer than two reply budgets,
// cut both links, then release the block MAC while file TX stays stalled.
static void disconnect(Board &b) {
    auto &c = b.c;
    c.net_tx_ready = c.file_tx_ready = 0;
    configure(b, false, 3); configure(b, true, 3);
    b.bar(false, true, 0x100, 2, 0);
    b.bar(true, true, 0x104, 2, 1);
    unsigned clocks = 0;
    auto step = [&] {
        require(++clocks < 30000, "stuck TX drain");
        b.tick();
        require(!(c.dma_valid && c.dma_write) &&
                !c.blk_irq && !c.fs_irq, "link loss published a result");
        if (b.blk_done) require(b.net.packets == 1, "block released live TX");
        if (b.fs_done) require(b.file.packets == 1, "file released live TX");
    };
    while (!c.net_tx_valid || !c.file_tx_valid) step();
    auto net = c.net_tx_data, file = c.file_tx_data;
    for (unsigned n = 0; n < 1100; ++n) {
        step();
        require(c.net_tx_valid && c.file_tx_valid && net == c.net_tx_data && file == c.file_tx_data,
                "changed TX during MAC stall");
    }
    c.net_online = c.file_online = 0;
    step();
    require(c.net_fenced && c.file_fenced, "lost link without fencing");
    c.blk_flr = c.fs_flr = 1;
    step();
    c.net_tx_ready = 1;
    while (!b.blk_done) step();
    require(c.file_tx_valid && c.file_tx_data == file && !b.file.packets, "file lost pending frame");
    c.file_tx_ready = 1;
    while (!b.fs_done) step();
    step();
    require(!b.bar(false, false, 20, 1, 0) && !b.bar(true, false, 20, 1, 0) &&
            c.net_fenced && c.file_fenced, "link loss reused a session");
    cerr << "PASSED independent MAC drain after link loss and function reset" << endl;
}

// A driver must acknowledge RO, but the queue must enforce it even for
// a driver that negotiates correctly and posts an otherwise valid OUT.
static void reject_write(Board &b) {
    b.net.read_only = true;
    b.power_on(512);
    auto wr = [&](unsigned at, unsigned n, unsigned value) { b.bar(false, true, at, n, value); };
    require(b.bar(false, false, 4, 4, 0) == 0x226, "missing RO feature");
    wr(20, 1, 1); wr(20, 1, 3);
    wr(12, 4, 6); wr(8, 4, 1); wr(12, 4, 19); wr(20, 1, 11);
    require(b.bar(false, false, 20, 1, 0) == 3, "ignored missing RO negotiation");
    wr(20, 1, 0);
    require(!b.bar(false, false, 20, 1, 0), "reset before RO retry");
    b.block.put(4, 2, 0x404); // mask INTx, keep bus mastering enabled
    configure(b, false, 4);
    wr(0x100, 2, 0);
    for (unsigned n = 0; n < 30000 && !b.c.blk_irq; ++n) b.tick();
    auto *ram = b.block.ram;
    require(b.c.blk_irq && ram[2048] == 1 && ram[514] == 1 && ram[520] == 1,
            "missing read-only IOERR completion");
    require(!b.net.packets && b.net.request.empty() && !b.volume.stores && !b.c.net_fenced,
            "read-only OUT reached storage");
    wr(20, 1, 0);
    b.net.read_only = false;
    cerr << "PASSED read-only negotiation and local OUT refusal without DDR or TX" << endl;
}

static void reject_ranges(Board &b) {
    struct Case {
        bool offered, negotiate;
        uint32_t type;
        uint64_t sector;
        uint32_t count, flags;
        uint8_t status;
    };
    for (Case test : {Case{false, false, 11, 8, 8, 0, 2}, Case{true, false, 11, 8, 8, 0, 2},
                      Case{true, true, 11, 8, 8, 1, 2}, Case{true, true, 11, 1, 8, 0, 1},
                      Case{true, true, 11, 504, 16, 0, 1}, Case{true, true, 11, 8, 264, 0, 1},
                      Case{false, false, 13, 8, 8, 0, 2}, Case{true, false, 13, 8, 8, 0, 2},
                      Case{true, true, 13, 8, 8, 2, 2}, Case{true, true, 13, 8, 0, 0, 1},
                      Case{true, true, 13, 511, 2, 1, 1}, Case{true, true, 13, 8, 257, 0, 1}}) {
        b.net.read_only = !test.offered;
        b.power_on(512);
        unsigned bit = 1u << (test.type == 11 ? 13 : 14);
        require(bool(b.bar(false, false, 4, 4, 0) & bit) == test.offered,
                "incorrect range feature advertisement");
        b.block.put(4, 2, 0x404);
        configure(b, false, 0, test.negotiate ? bit : 0);
        auto *ram = b.block.ram;
        auto put = [&](unsigned at, uint32_t data) { memcpy(ram + at, &data, sizeof data); };
        // Header, then a 16-byte range spanning descriptors at byte 3.
        put(8, 19); put(16, Endpoint::first + 8192); put(24, 13);
        put(4096, test.type); put(4100, 0); put(4104, 0); put(4108, 0);
        uint8_t range[16];
        memcpy(range, &test.sector, 8);
        memcpy(range + 8, &test.count, 4);
        memcpy(range + 12, &test.flags, 4);
        memcpy(ram + 4112, range, 3);
        memcpy(ram + 8192, range + 3, 13);
        ram[2048] = 0xff;
        b.bar(false, true, 0x100, 2, 0);
        for (unsigned n = 0; n < 30000 && !b.c.blk_irq; ++n) b.tick();
        require(b.c.blk_irq && ram[2048] == test.status && ram[514] == 1 && ram[520] == 1,
                "missing exact range refusal");
        require(!b.net.packets && b.net.request.empty() && !b.volume.stores && !b.c.net_fenced,
                "refused range reached storage");
    }
    b.net.read_only = false;
    cerr << "PASSED discard and write-zeroes negotiation, flags and bounds refused without DDR or TX" << endl;
}

static void quorum_geometry(Board &b) {
    constexpr unsigned logical_block = 1u << 6;
    b.power_on(512, true);
    auto rd = [&](unsigned at) { return b.bar(false, false, at, 4, 0); };
    auto wr = [&](unsigned at, unsigned n, unsigned value) { b.bar(false, true, at, n, value); };
    require(rd(4) == (0x206 | logical_block) && rd(0x308) == 4096 &&
            rd(0x30c) == 1 && rd(0x314) == 4096, "wrong quorum block geometry");
    wr(20, 1, 1); wr(20, 1, 3);
    wr(12, 4, 6); wr(8, 4, 1); wr(12, 4, 19); wr(20, 1, 11);
    require(b.bar(false, false, 20, 1, 0) == 3, "ignored missing logical block negotiation");
    wr(20, 1, 0);
    require(!b.bar(false, false, 20, 1, 0), "reset before quorum block retry");
    b.block.put(4, 2, 0x404);
    configure(b, false, 0, logical_block);
    auto *ram = b.block.ram;
    auto put = [&](unsigned at, uint32_t data) { memcpy(ram + at, &data, sizeof data); };
    // One 4 KiB segment at sector 1 is in range but not aligned.
    put(16, Endpoint::first + 2048); put(24, 1); put(28, 2); put(4104, 1);
    ram[2048] = 0xff;
    wr(0x100, 2, 0);
    for (unsigned n = 0; n < 30000 && !b.c.blk_irq; ++n) b.tick();
    require(b.c.blk_irq && ram[2048] == 1 && ram[514] == 1 && ram[520] == 1,
            "missing unaligned quorum OUT refusal");
    require(!b.net.packets && b.net.request.empty() && !b.volume.stores && !b.c.net_fenced,
            "unaligned quorum OUT reached storage");
    wr(20, 1, 0);
    cerr << "PASSED quorum block geometry and unaligned OUT refusal without DDR or TX" << endl;
}

static void management_faults(Board &b) {
    auto map = b.resources(512);
    auto block = b.fixture(false), file = b.fixture(true);
    auto offline = [&] {
        require(!b.c.net_online && !b.c.file_online && !b.enable_calls,
                "partial boot enabled a link");
    };
    auto boot = [&] {
        b.cold_reset();
        b.enable_calls = 0;
        return tidefs_boot(&b.bus, &map, &block, &file);
    };
    b.cold_reset();
    b.c.ddr_admitted = 0;
    require(tidefs_boot(&b.bus, &map, &block, &file) == TIDEFS_REFUSED,
            "boot consumed a grant before DDR admission");
    offline();
    b.c.ddr_admitted = 1;
    uint32_t reply = 0;
    require(b.manage(true, 128, map.region, reply) == TIDEFS_REFUSED,
            "management address aliased the reserved region register");
    require(b.manage(false, 128 + 31, 0, reply) == TIDEFS_REFUSED,
            "management status leaked through an alias");
    auto region = map.region;
    map.region ^= 1;
    require(tidefs_boot(&b.bus, &map, &block, &file) == TIDEFS_REFUSED,
            "boot reached a DDR aperture not reserved for this card");
    offline();
    map.region = region;
    require(tidefs_boot(&b.bus, &map, &block, &file) == TIDEFS_ACK && b.enable_calls == 1 &&
            b.c.net_online && b.c.file_online,
            "pre-admission rejection changed board state");
    map.tag[0] = 0;
    require(boot() == TIDEFS_REFUSED, "invalid map accepted");
    offline();
    map = b.resources(512);
    file.key[0] = 0;
    require(boot() == TIDEFS_REFUSED, "invalid second grant accepted");
    offline();
    file = b.fixture(true);
    b.lose_reply = 62; // Commit already succeeded; the generation read did not.
    require(boot() == TIDEFS_UNCERTAIN, "lost generation read ignored");
    offline();
    b.lose_reply = -1;
    require(boot() == TIDEFS_ACK && b.enable_calls == 1 && b.c.net_online && b.c.file_online,
            "valid boot refused");

    require(tidefs_retire(&b.bus, false, 1) == TIDEFS_ACK &&
            !b.c.net_online && b.c.file_online, "not an isolated retirement");
    auto next = block;
    next.session[0] = 2;
    next.generation[4] = 1;
    next.key[0] = 3;
    next.serial[0] = 42;
    require(tidefs_rebind(&b.bus, false, &block, &next) == TIDEFS_BAD_GRANT &&
            !b.c.net_online && b.c.file_online, "changed serial enabled block");
    next.serial[0] = 0;
    b.lose_reply = 46; // Lose the ACK on the write that installs the grant.
    require(tidefs_rebind(&b.bus, false, &block, &next) == TIDEFS_UNCERTAIN &&
            !b.c.net_online && b.c.file_online && b.enable_calls == 1,
            "unconfirmed block install enabled a link");
    b.lose_reply = -1;
    uint32_t status;
    require(b.manage(false, 31, 0, status) == TIDEFS_ACK && (status & 7) == 7,
            "test did not lose an accepted install");
    b.lose_reply = 61;
    require(tidefs_retire(&b.bus, true, 2) == TIDEFS_UNCERTAIN && !b.c.file_online,
            "unconfirmed retirement reported clean return");
    b.lose_reply = -1;
    cerr << "PASSED firmware refuses unsafe boot, replacement and retirement" << endl;
}

static void contention() {
    Board b;
    for (Endpoint *e : {&b.block, &b.fs}) {
        auto p = mmap(nullptr, Endpoint::limit - Endpoint::first, PROT_READ | PROT_WRITE,
                      MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
        require(p != MAP_FAILED, "stress DMA memory");
        e->ram = static_cast<uint8_t *>(p);
        e->put(4, 2, 4); // bus master
    }
    auto &c = b.c;
    management_faults(b);
    reject_write(b);
    reject_ranges(b);
    quorum_geometry(b);
    b.power_on(512);
    b.block.put(4, 2, 4);
    auto &v = b.volume, &h = b.hip, &f = b.ordinary;
    // Reset each function during write demand while its neighbour keeps
    // running. Then make all three drain a burst across a bank boundary.
    for (unsigned epoch = 0; epoch < 3; ++epoch) {
        configure(b, false, epoch); configure(b, true, epoch);
        b.bar(false, true, 0x100, 2, 0);
        b.bar(true, true, 0x100, 2, 0); b.bar(true, true, 0x104, 2, 1);
        bool blk_stop = false, fs_stop = false, blk_done = false, fs_done = false;
        unsigned overlap = 0, clocks = 0;
        while (!(blk_done && fs_done)) {
            require(++clocks < 30000, "stuck shared DDR");
            // All three must own or request words in bank zero at once.
            if (v.issued < 128 && h.issued < 128 && f.issued < 128 &&
                !v.drained() && !h.drained() && !f.drained()) ++overlap;
            // Wait for contention before initiating a reset. The BAR
            // crossings stagger the three doorbells by several clocks.
            if (!blk_stop && overlap && (epoch == 0 ? v.stores >= 8 && v.issued > v.stores : v.reads > v.loads))
                c.blk_flr = blk_stop = true;
            bool fs_reading = h.reads && f.reads && (h.reads > h.loads || f.reads > f.loads);
            if (!fs_stop && overlap && (epoch == 1 ? h.stores >= 8 && h.issued > h.stores : fs_reading))
                c.fs_flr = fs_stop = true;
            b.tick();
            require(!c.blk_irq && !c.fs_irq && !c.net_tx_valid && !c.file_tx_valid &&
                    !(c.dma_valid && c.dma_write),
                    "cancelled request escaped");
            blk_done |= b.blk_done;
            fs_done |= b.fs_done;
        }
        require(overlap && blk_stop && fs_stop, "no three-way DDR contention");
        require(b.bar(false, false, 20, 1, 0) == 0 && b.bar(true, false, 20, 1, 0) == 0,
                "incomplete function reset");
        cerr << "DDR contention " << epoch << ": " << clocks << " clocks, " << overlap
             << " with three ports pending, returns " << v.loads << '/' << f.loads << '/' << h.loads << endl;
        require(v.loads == (epoch == 0 ? 0 : 256) && h.loads == (epoch == 1 ? 0 : 256) &&
                f.loads == h.loads, "incomplete burst across banks");
        auto check = [](Ddr &port, const uint8_t *payload) {
            require(port.drained() && port.stores && port.stores <= 256, "bad reset drain");
            require(!memcmp(port.words.data(), payload, port.stores*32), "wrong guest bytes");
            port.clear();
        };
        check(v, b.block.ram + 4096 + 16);
        check(h, b.fs.ram + 4096);
        check(f, b.fs.ram + 16384 + 4096);
    }
    cerr << "PASSED shared DDR arbitration, function reset and reuse" << endl;
    disconnect(b);
    c.final();
}
