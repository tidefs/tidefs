// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Clock the LiteX card with LiteDRAM and a DFI-level DDR3 model.
#include "Vtidefs_ddr_sim.h"
#include "../firmware/card.h"
#include "../firmware/provision.h"
#include <algorithm>
#include <array>
#include <deque>
#include <cerrno>
#include <fcntl.h>
#include <cstdio>
#include <cstring>
#include <iostream>
#include <stdexcept>
#include <string>
#include <vector>
#include <unistd.h>

using Card = Vtidefs_ddr_sim;
using namespace std;

static void require(bool valid, const char *why) {
    if (!valid) throw runtime_error(why);
}

// Two dedicated MAC links. Management uses separate, private streams:
// the card cannot program its grants from an Ethernet packet.
struct Mac {
    int ethernet = -1, manager = -1;
    tidefs_grant active{};
    vector<uint8_t> lost, saved;
    bool writing = false, retried = false, read_only = false, single_session = false;
    deque<vector<uint8_t>> sent;
    unsigned withheld = 0, grants = 0;
    uint64_t sync_id = 0;
    bool sync_returned = false, lose_file_sync = false, lose_block_commit = false;
    vector<uint8_t> delayed_sync;

    void connect(int frames, int control) {
        ethernet = frames;
        manager = control;
        int flags = fcntl(frames, F_GETFL);
        require(flags >= 0 && !fcntl(frames, F_SETFL, flags | O_NONBLOCK), "nonblocking MAC");
    }

    tidefs_grant receive_grant() const {
        tidefs_grant next;
        auto bytes = reinterpret_cast<uint8_t *>(&next);
        for (size_t i = 0; i < sizeof next;) {
            auto n = read(manager, bytes+i, sizeof next-i);
            if (n < 0 && errno == EINTR) continue;
            require(n > 0, "lost management grant");
            i += n;
        }
        return next;
    }
    void admit(const tidefs_grant &next) {
        active = next;
        first_packet = packets;
        refusals = 0;
        read_only = next.block_mode == TIDEFS_BLOCK_RO;
        ++grants;
    }
    void drain() const {
        require(drained() && (single_session || retried) && lost.empty(), "missing MAC retry or unfinished handback");
        require(write(manager, "D", 1) == 1, "lost handback");
    }
    // Guest syscalls can split. Measure the actual FUSE frames on the
    // ordinary lane, which has only one operation in flight at a time.
    bool reading = false, full_write = false, full_read = false;
    bool saw_sparse_copy = false;
    bool saw_block_refusal = false;
    bool saw_zeroout_refusal = false;
    void check_file(const vector<uint8_t> &request, const vector<uint8_t> &reply) {
        if (request[20] != 'F' || request[60] || request[61]) return;
        constexpr unsigned payload = 128 * 1024;
        uint32_t length, code;
        const auto &packet = request[62] ? request : reply;
        require(packet.size() == 672, "missing file sector");
        memcpy(&length, packet.data()+128, 4);
        memcpy(&code, packet.data()+132, 4);
        if (request[62]) {
            reading = code == 15; // FUSE_READ
            if (code == 16) { // FUSE_WRITE
                cerr << "FUSE write request bytes " << length << endl;
                full_write |= length == payload + 80;
            }
        } else if (reading && !code) {
            cerr << "FUSE read reply bytes " << length << endl;
            full_read |= length == payload + 16;
        } else if (code == uint32_t(-EROFS)) {
            ++refusals;
        }
    }
    // Check the initial raw sequence separately from the later format,
    // file copy and read-only remount. Linux chooses the filesystem extents.
    unsigned writes = 0;
    bool need_flush = false, need_read = false;
    uint64_t disk_written = 0, disk_read = 0;
    bool disk_flushed = false;
    void check_block(uint8_t op, uint64_t sector, uint32_t length) {
        require(op != 1 || !read_only, "write on read-only grant");
        if (grants != 1) {
            if (grants == 3 && op == 1) disk_written += length;
            if (grants == 3 && op == 2 && disk_written) disk_flushed = true;
            if (grants == 4 && !op) disk_read += length;
            return;
        }
        if (need_flush) {
            require(op == 2 && !sector && !length, "expected flush after write");
            need_flush = false;
            need_read = true;
        } else if (need_read) {
            require(!op && sector == 8 && length == 4096, "expected read after flush");
            need_read = false;
        } else if (op == 1) {
            constexpr uint64_t sectors[] = {8, 7, 255, 32};
            constexpr uint32_t lengths[] = {4096, 1024, 512, 512};
            require(writes < 4 && sectors[writes] == sector && lengths[writes] == length,
                    "wrong block write extent");
            need_flush = !writes;
            ++writes;
        }
    }
    void receive(bool files) {
        // Both test links preserve frame order up to the loss point.
        // A missing reply must never hold a clock or the other port.
        vector<uint8_t> reply(673);
        auto n = read(ethernet, reply.data(), reply.size());
        if (n < 0 && (errno == EAGAIN || errno == EINTR)) return;
        require(n > 0, "lost MAC descriptor");
        if (n < 14 || reply[12] != 0x88 || reply[13] != 0xb5) return;
        require(n == 160 || n == 672, "bad storage response length");
        reply.resize(n);
        require(!sent.empty(), "unexpected storage response");
        auto request = move(sent.front());
        sent.pop_front();
        require(!memcmp(reply.data()+64, request.data()+request.size()-32, 32), "reply order");
        if (!files && (reply[63] & 8)) {
            uint32_t length;
            uint16_t ordinal;
            memcpy(&length, request.data()+56, sizeof length);
            memcpy(&ordinal, request.data()+60, sizeof ordinal);
            const auto op = request[62];
            const bool terminal = op == 1 ? length == (uint32_t(ordinal) + 1) * 512 :
                                  (op == 6 || op == 7) && ordinal == 0;
            require(n == 160 && terminal && (reply[63] & 3) == 1 &&
                    !memcmp(reply.data()+96, request.data()+96, 8), "invalid block edit refusal");
            saw_block_refusal |= op == 1;
            saw_zeroout_refusal |= op == 7;
            cerr << "Observed terminal " << (op == 7 ? "write-zeroes" : op == 6 ? "discard" : "OUT")
                 << " refusal at unchanged generation" << endl;
        }
        if (files && request.size() == 672 && request[20] == 'F' && request[62] == 1 &&
                !request[60] && !request[61]) {
            uint32_t length, opcode;
            memcpy(&length, request.data() + 128, sizeof length);
            memcpy(&opcode, request.data() + 132, sizeof opcode);
            if (opcode == 47 && length == 96) { // FUSE_COPY_FILE_RANGE: header + seven words.
                uint64_t count;
                memcpy(&count, request.data() + 128 + 40 + 5*8, sizeof count);
                saw_sparse_copy |= count == 3 * 128 * 1024;
            }
        }
        if (lose_file_sync && request[20] == 'F' && !request[60] && !request[61]) {
            if (request.size() == 672 && request[62] == 1 && request[132] == 20) {
                require(!sync_id, "unexpected second FSYNC upload");
                memcpy(&sync_id, request.data()+40, sizeof sync_id);
            }
            if (sync_id && request[62] == 0 && !memcmp(request.data()+40, &sync_id, sizeof sync_id)) {
                require(withheld < 2 && reply.size() == 672 && reply[128] == 16 &&
                        !reply[129] && !reply[130] && !reply[131] &&
                        !reply[132] && !reply[133] && !reply[134] && !reply[135],
                        "expected successful FSYNC reply");
                if (!withheld) {
                    lost = move(request); saved = move(reply);
                } else {
                    require(lost == request && saved == reply, "changed FSYNC fetch retry");
                    lost.clear(); saved.clear();
                }
                ++withheld;
                return;
            }
        }
        if (lose_block_commit && request[62] == 1 && (reply[63] & 2)) {
            // The authenticated owner has a stable quorum receipt. Drop only
            // this terminal response and its identical cached retransmission.
            require(!files && withheld < 2 && request.size() == 672 &&
                    request[48] == 32 && request[56] == 0 && request[57] == 16 && request[60] == 7,
                    "wrong quorum block commit reply");
            if (!withheld) {
                lost = move(request); saved = move(reply);
            } else {
                require(lost == request && saved == reply, "changed quorum block retry");
                lost.clear(); saved.clear();
            }
            ++withheld;
            cerr << "Withheld committed quorum block reply " << withheld << endl;
            return;
        }
        if (single_session) {
            require(replies.size() < 2, "too many pending MAC replies");
            replies.push_back(move(reply));
            return;
        }
        if (files) check_file(request, reply);
        uint64_t sector;
        memcpy(&sector, request.data()+48, sizeof sector);
        // Count only part zero and don't count a withheld reply's retry.
        if (!files && !request[60] && !request[61] && lost.empty()) {
            uint32_t length;
            memcpy(&length, request.data()+56, sizeof length);
            check_block(request[62], sector, length);
        }
        if (!files && grants == 1 && request[62] == 1 && sector == 32) {
            // Linux issued an asynchronous single-sector write at 16 KiB.
            // Neither the original reply nor the cached retry reaches RX.
            require(retried && withheld < 2 && (reply[63] & 2), "unexpected block loss");
            if (!withheld) {
                lost = move(request); saved = move(reply);
            } else {
                require(lost == request && saved == reply, "changed ambiguous write");
                lost.clear(); saved.clear();
            }
            ++withheld;
            return;
        }
        bool priority = files && request[20] == 'H';
        if (!priority && !retried && request[62] == 1) {
            if (!request[60] && !request[61])
                writing = !files || (request.size() == 672 && request[132] == 16);
            if (writing && (reply[63] & 2)) {
                // Withhold the first terminal write acknowledgment. The
                // RTL, not this model, must request the same sector again.
                if (lost.empty()) {
                    lost = request;
                    saved = reply;
                    return;
                }
                require(lost == request && saved == reply, "changed write retry");
                lost.clear(); saved.clear(); retried = true;
            }
        }
        require(replies.size() < 2, "too many pending MAC replies");
        replies.push_back(move(reply));
    }
    vector<uint8_t> request;
    deque<vector<uint8_t>> replies;
    size_t cursor = 0;
    unsigned packets = 0, first_packet = 0, refusals = 0;

    bool drained() const {
        return request.empty() && sent.empty() && replies.empty() && delayed_sync.empty() && !cursor;
    }
    void send_frame(vector<uint8_t> &frame) {
        require(sent.size() < 4, "too many unanswered frames");
        require(write(ethernet, frame.data(), frame.size()) == ssize_t(frame.size()),
                "short MAC transmission");
        sent.push_back(move(frame));
        frame.clear();
    }
    void transmit(bool online, bool valid, bool ready, uint64_t data, unsigned keep, bool last) {
        require(valid || request.empty(), "gap in TX frame");
        if (!valid || !ready) return;
        require(keep == 255 && request.size() < 672, "bad TX lanes");
        for (int j = 0; j < 8; ++j) request.push_back(data >> (8*j));
        if (!last) return;
        require(request.size() == 160 || request.size() == 672, "short frame");
        // A disconnected MAC can still drain its client interface. Do not
        // send a test frame to a peer after the link has gone down.
        if (!online) {
            require(request.size() == 672, "lost a partial write on link failure");
            request.clear();
        } else if (!single_session && request.size() == 672 && request[20] == 'F' && !request[60] && !request[61] &&
                   request[132] == 20 && !sync_returned) {
            // Schedule the first FSYNC on the test wire, not by sleeping
            // in Linux. Neither the MAC nor either clock stops here.
            require(delayed_sync.empty() && !sync_id, "sync delayed past its reply budget");
            memcpy(&sync_id, request.data()+40, sizeof sync_id);
            delayed_sync.swap(request);
        } else send_frame(request);
        ++packets;
    }
    void drive(CData &valid, QData &data, CData &last) {
        valid = !replies.empty();
        if (!valid) return;
        auto &reply = replies.front();
        memcpy(&data, reply.data() + cursor, 8);
        cursor += 8;
        last = cursor == reply.size();
        if (last) {
            // File reply fetch, not the upload acknowledgment. The guest
            // checks the actual fsync result before collecting block EIO.
            if (!lose_file_sync && sync_id && reply[20] == 'F' && reply[62] == 0 &&
                !memcmp(reply.data()+40, &sync_id, sizeof sync_id)) {
                sync_returned = true;
                sync_id = 0;
            }
            cursor = 0;
            replies.pop_front();
        }
    }
};

// A passive scoreboard. Only LiteDRAM drives data and decides when to
// service each port. Each queue may have one store or a burst of reads.
struct Ddr {
    using Word = array<uint32_t, 8>;
    vector<Word> words;
    unsigned base, issued = 0, stores = 0, reads = 0, loads = 0;
    unsigned held = 0, total = 0;
    bool stalled = false;

    Ddr(unsigned start, unsigned count) : words(count), base(start) {}
    bool drained() const { return !stalled && issued == stores && reads == loads; }
    bool complete() const { return drained() && loads && loads == stores; }
    void clear() { issued = stores = reads = loads = 0; }
    void check(bool cmd, bool ready, bool we, unsigned at,
               bool valid, bool demand, uint32_t lanes, const VlWide<8> &data,
               bool returned, bool receive, const VlWide<8> &result) {
        require(receive && valid == (stores < issued), "DDR data reservation");
        if (valid && demand) {
            require(lanes == UINT32_MAX, "partial DDR store");
            memcpy(words[stores++].data(), &data[0], 32);
        }
        if (returned) {
            ++total;
            require(loads < reads, "unexpected DDR return");
            require(!memcmp(words[loads++].data(), &result[0], 32), "DDR data mismatch");
        }
        unsigned offer = (at << 1) | we;
        require(!stalled || (cmd && offer == held), "changed DDR offer");
        stalled = cmd && !ready;
        held = offer;
        if (!cmd || !ready) return;
        if (we && reads) {
            require(complete(), "incomplete DDR pass");
            clear();
        }
        unsigned index = we ? issued++ : reads++;
        require(at == base + index && index < words.size(), "DDR address outside queue allocation");
        require(we ? issued == stores + 1 : (issued == stores && reads <= stores), "DDR order");
    }
};

#include "endpoint.h"

struct Board {
    Card c;
    bool resetting_file = false, saw_fence = false, saw_file_timeout = false;
    unsigned file_at_fence = 0, block_at_fence = 0;
    Endpoint block{false}, fs{true};
    Mac net, file;
    static constexpr unsigned region = 511, base = region << 15, mgmt_origin = 0x20000000;
    Ddr volume{base + 7*4096, 4096}, hip{base, 4224}, ordinary{base + 8192, 4224};

    // Transport-only fault injection: lose the response, not the transaction.
    int lose_reply = -1;
    unsigned enable_calls = 0;
    tidefs_bus bus{this, transfer, enable};

    int serial = -1, fences = -1, supervisor = -1;
    bool cut_retirement_reply = false, cut_rebind_reply = false, bridge_loss = false;
    bool cut_block_return = false;
    bool cut_pair_reply = false, cut_pair_install = false, expect_sparse_copy = false;
    bool expect_block_refusal = false;
    bool expect_unused_file = false;
    unsigned serial_offset = 0;
    bool refused_ambiguous_return = false;
    tidefs_provision provisioning{&bus, this, read_serial, reply_serial, false, {}, {}};
    static int read_serial(void *context) {
        auto &board = *static_cast<Board *>(context);
        uint8_t byte;
        ssize_t n;
        do { n = read(board.serial, &byte, 1); } while (n < 0 && errno == EINTR);
        if (n != 1) return -1;
        if (board.serial_offset++ == 12 && byte == 6 && board.cut_pair_install)
            board.lose_reply = 60; // Lose the second grant's install ACK.
        return byte;
    }
    static bool reply_serial(void *context, const uint8_t *bytes, unsigned count) {
        auto &board = *static_cast<Board *>(context);
        bool retired = board.cut_retirement_reply && board.provisioning.retired[0];
        bool admitted = ((board.cut_rebind_reply && bytes[12] == 4) ||
                         (board.cut_pair_reply && bytes[12] == 6)) && bytes[13] == TIDEFS_ACK;
        board.serial_offset = 0;
        if (board.cut_pair_install && bytes[12] == 6) {
            require(bytes[13] == TIDEFS_UNCERTAIN && board.provisioning.retired[0] &&
                    board.provisioning.retired[1] && !board.c.net_online && !board.c.file_online,
                    "second grant ambiguity enabled a link");
        }
        if ((board.bridge_loss || board.net.lose_block_commit) && bytes[12] == 2 && bytes[13] == TIDEFS_BAD_STATE)
            board.refused_ambiguous_return = true;
        if (admitted)
            require(!board.provisioning.retired[0] && board.c.net_online && board.c.file_online,
                    "reply cut before replacement took effect");
        if (retired || admitted) {
            require(write(board.serial, bytes, 13) == 13, "failed to cut serial reply");
            // Let the host consume the partial reply before the PTY closes.
            uint8_t extra;
            require(recv(board.fences, &extra, 1, 0) == 0, "host accepted a partial reply");
            return false;
        }
        return write(board.serial, bytes, count) == ssize_t(count);
    }

    static void enable(void *context, unsigned mask, bool allow) {
        auto &board = *static_cast<Board *>(context);
        if (allow) ++board.enable_calls;
        if (mask & 1) board.c.net_online = allow;
        if (mask & 2) board.c.file_online = allow;
    }
    static tidefs_result transfer(void *context, bool write, unsigned at, uint32_t data,
                                  uint32_t *reply) {
        return static_cast<Board *>(context)->manage(write, at, data, *reply);
    }

    Board() {
        c.mgmt_cyc = c.mgmt_stb = c.mgmt_we = c.mgmt_cti = c.mgmt_bte = 0;
        c.mgmt_sel = 15;
        c.net_online = c.file_online = 0;
        c.net_tx_ready = c.file_tx_ready = 1;
        c.net_rx_good = c.file_rx_good = 1;
        c.net_rx_keep = c.file_rx_keep = 255;
        c.dma_ready = 1;
        c.cpl_valid = c.cpl_failed = 0;
    }
    // One Wishbone Classic transaction. Sample the result before the
    // terminating edge. A rejected operation must not return any data.
    tidefs_result manage(bool write, unsigned address, uint32_t data, uint32_t &result) {
        c.mgmt_adr = (mgmt_origin >> 2) + address; c.mgmt_we = write; c.mgmt_dat_w = data;
        c.mgmt_cyc = c.mgmt_stb = 1;
        tick();
        bool terminated = c.mgmt_ack != c.mgmt_err;
        bool accepted = c.mgmt_ack;
        result = c.mgmt_dat_r;
        if (write || !accepted) require(!result, "management data leak");
        tick();
        c.mgmt_cyc = c.mgmt_stb = 0;
        c.mgmt_dat_w = 0;
        if (!terminated || int(address) == lose_reply) return TIDEFS_UNCERTAIN;
        return accepted ? TIDEFS_ACK : TIDEFS_REFUSED;
    }
    static void confirmed(tidefs_result rc, const char *action) {
        if (rc != TIDEFS_ACK)
            throw runtime_error(string(action) + " refused (" + to_string(rc) + ")");
    }
    static tidefs_grant fixture(bool files) {
        tidefs_grant grant{};
        grant.session[0] = grant.generation[0] = 1;
        grant.key[0] = 1 + files;
        if (!files) grant.sectors[0] = 16;
        return grant;
    }
    static tidefs_map resources(uint32_t timeout) {
        tidefs_map map{region,
                       {Endpoint::first, Endpoint::limit, 0x10000000002, 0x20000000002, 0x42, timeout},
                       {Endpoint::first, Endpoint::limit, 0x30000000002, 0x40000000002, 0x43, timeout}, {}};
        constexpr char tag[] = "cardfs-parent-home-01-lab-0123456789";
        static_assert(sizeof tag == sizeof map.tag + 1);
        memcpy(map.tag, tag, sizeof map.tag);
        return map;
    }
    void cold_reset() {
        tidefs_provision_forget(&provisioning);
        c.net_online = c.file_online = c.ddr_admitted = 0;
        c.bar_reply_ready = 1;
        c.net_tx_reset = c.net_rx_reset = c.file_tx_reset = c.file_rx_reset = c.cold_reset = c.pcie_reset = 1;
        for (int level : {0, 1, 0}) {
            c.net_tx_clk = c.net_rx_clk = c.file_tx_clk = c.file_rx_clk = c.clk = c.pcie_clk = level;
            c.eval();
        }
        c.net_tx_reset = c.net_rx_reset = c.file_tx_reset = c.file_rx_reset = c.cold_reset = c.pcie_reset = 0;
        c.ddr_admitted = 1; // The DDR model needs no PHY calibration.
    }
    void power_on(uint32_t timeout = 32768, bool single_block = false) {
        auto map = resources(timeout);
        auto volume = net.manager < 0 ? fixture(false) : net.receive_grant();
        auto filesystem = file.manager < 0 ? fixture(true) : file.receive_grant();
        if (net.manager < 0) volume.block_mode = single_block ? TIDEFS_BLOCK_QUORUM :
            net.read_only ? TIDEFS_BLOCK_RO : TIDEFS_BLOCK_RW;
        cold_reset();
        confirmed(tidefs_boot(&bus, &map, &volume, &filesystem), "board boot");
        if (net.manager >= 0) net.admit(volume);
        if (file.manager >= 0) file.admit(filesystem);
    }

    bool blk_done = false, fs_done = false, bar_done = false;
    uint32_t result = 0;
    unsigned bar_count = 0, bar_replies = 0;
    void pcie_edge() {
        require(!c.blk_quarantine && !c.fs_quarantine, "DMA quarantine");
        require(!(c.blk_flr && c.blk_irq) && !(c.fs_flr && c.fs_irq), "interrupt during FLR");
        if (c.blk_reset_done) {
            require(c.blk_flr && volume.drained(), "unexpected block FLR or live DDR");
            blk_done = true;
        }
        if (c.fs_reset_done) {
            require(c.fs_flr && hip.drained() && ordinary.drained(), "unexpected file FLR or live DDR");
            fs_done = true;
        }
        bool accepted = c.bar_valid && c.bar_ready;
        if (accepted) require(++bar_count == bar_replies+1, "duplicate BAR request");
        if (c.bar_reply_valid && c.bar_reply_ready) {
            require(++bar_replies == bar_count && !bar_done, "unexpected BAR result");
            result = c.bar_result;
            bar_done = true;
        }
        auto completion = (c.dma_function ? fs : block).transfer(c);
        block.interrupt(c.blk_irq);
        fs.interrupt(c.fs_irq);
        c.pcie_clk = 1; c.eval();
        if (accepted) c.bar_valid = 0;
        if (blk_done) c.blk_flr = 0;
        if (fs_done) c.fs_flr = 0;
        completion.drive(c);
        c.pcie_clk = 0; c.eval();
    }

    // Rising edges in tenths of a ps. Distinct phases modulo 5 for MACs
    // avoid coincident PCIe and sys edges. 100 MHz sys, 125 MHz PCIe,
    // 156.25 MHz MACs (±78 ppm).
    uint64_t sys = 0, nt = 1101, nr = 2303, ft = 3407, fr = 4809, pci = 5605;
    void client_clocks() {
        sys += 100000;
        for (;;) {
            auto edge = min({nt, nr, ft, fr, pci});
            if (edge > sys) return;
            if (edge == pci) {
                c.eval(); pcie_edge();
                pci += 80000;
                continue;
            }
            if (edge == nr) net.drive(c.net_rx_valid, c.net_rx_data, c.net_rx_last);
            if (edge == fr) file.drive(c.file_rx_valid, c.file_rx_data, c.file_rx_last);
            c.eval();
            if (edge == nt)
                net.transmit(c.net_online, c.net_tx_valid, c.net_tx_ready,
                             c.net_tx_data, c.net_tx_keep, c.net_tx_last);
            if (edge == ft)
                file.transmit(c.file_online, c.file_tx_valid, c.file_tx_ready,
                              c.file_tx_data, c.file_tx_keep, c.file_tx_last);
            require(!(edge == nr && c.net_rx_drop) && !(edge == fr && c.file_rx_drop),
                    "lost a storage reply in the MAC bridge");
            c.net_tx_clk = edge == nt;
            c.net_rx_clk = edge == nr;
            c.file_tx_clk = edge == ft;
            c.file_rx_clk = edge == fr;
            c.eval();
            if (edge == nt) nt += 64000;
            if (edge == nr) nr += 64005;
            if (edge == ft) ft += 63995;
            if (edge == fr) fr += 64000;
            c.net_tx_clk = c.net_rx_clk = c.file_tx_clk = c.file_rx_clk = 0;
        }
    }

    void tick() {
        c.clk = 0;
        blk_done = fs_done = bar_done = false;
        client_clocks();
        c.eval();
        require(!c.ddr_bad_write && !c.ddr_bad_read, "shared DDR beat lost or routed twice");
#define DDR(model, p) model.check(c.p##_cmd_valid, c.p##_cmd_ready, c.p##_cmd_we, c.p##_cmd_addr, \
        c.p##_wdata_valid, c.p##_wdata_ready, c.p##_wdata_we, c.p##_wdata_data, \
        c.p##_rdata_valid, c.p##_rdata_ready, c.p##_rdata_data)
        DDR(volume, ddr); DDR(hip, hip_ddr); DDR(ordinary, fs_ddr);
#undef DDR
        c.clk = 1; c.eval();
        if (c.file_online && c.file_fenced && !resetting_file) {
            require(file.lose_file_sync && file.withheld == 2, "unexpected filesystem fence");
            if (!saw_file_timeout) {
                file_at_fence = file.packets;
                block_at_fence = net.packets;
                saw_file_timeout = true;
                cerr << "Observed file fence after two dropped successful sync replies" << endl;
            }
            require(file.packets == file_at_fence, "file transmission after fence");
        }
        if (c.net_online && c.net_fenced) {
            require(bridge_loss || ((net.grants == 1 || net.lose_block_commit) && net.withheld == 2),
                    "unexpected volume fence");
            if (!saw_fence) {
                if (!bridge_loss && !net.lose_block_commit)
                    require(file.sync_returned, "no file sync during volume timeout");
                file_at_fence = file.packets;
                block_at_fence = net.packets;
                saw_fence = true;
            }
            require(net.packets == block_at_fence, "block transmission after fence");
        }
    }
    // A reprobe can reset more than once. Only replace after actual I/O.
    // The test manager, not the guest, selects the next grant.
    void replace(bool files) {
        if (!files && net.grants == 1) {
            require(net.writes == 4 && !net.need_flush && !net.need_read, "missing block sequence");
            require(saw_fence && c.net_fenced && file.packets > file_at_fence,
                    "no file traffic while block fenced");
            cerr << "PASSED file I/O while block fenced after two lost acknowledgments" << endl;
        }
        confirmed(tidefs_retire(&bus, files, 100000), "retirement");
        auto &port = files ? file : net;
        if (files && file.grants == 2) require(file.refusals >= 3, "missing restricted EROFS replies");
        port.drain();
        auto next = port.receive_grant();
        confirmed(tidefs_rebind(&bus, files, &port.active, &next), "replacement");
        port.admit(next);
        if (files) resetting_file = false;
        uint64_t number;
        memcpy(&number, next.session, sizeof number);
        cerr << "Replaced " << (files ? "file" : "block") << " session " << number << endl;
    }
    uint32_t bar(bool function, bool write, unsigned at, unsigned n, uint32_t value) {
        require((n == 1 || n == 2 || n == 4) && at < 4096 && !(at % n), "BAR alignment");
        unsigned shift = 8*(at % 4);
        c.bar_function = function; c.bar_write = write; c.bar_valid = 1;
        c.bar_address = at & ~3u;
        c.bar_enable = ((1u << n)-1) << (at % 4);
        c.bar_data = value << shift;
        auto &port = function ? file : net;
        bool released = write && at == 20 && n == 1 && value == 0 && port.packets > port.first_packet;
        if (function && released) resetting_file = true;
        for (int i = 0; i < 128; ++i) {
            tick();
            if (!bar_done) continue;
            uint32_t answer = (result >> shift) & (UINT32_MAX >> (32-8*n));
            if (released && !port.single_session && port.grants < (function ? 3 : 4)) replace(function);
            if (!write && at == 0x200) require(!(answer & 2), "queue needs reset");
            return answer;
        }
        throw runtime_error("BAR timeout");
    }
    void reset(bool function, bool shutting_down = false) {
        require(shutting_down || !function || !file.packets, "unexpected live function reset");
        (function ? c.fs_flr : c.blk_flr) = 1;
        for (int i = 0; i < 200000; ++i) {
            tick();
            if (function ? fs_done : blk_done) {
                require(bar(function, false, 20, 1, 0) == 0, "FLR left nonzero status");
                return;
            }
        }
        throw runtime_error("reset drain timeout");
    }
    void run(int a, int b) {
        for (;;) {
            pollfd fds[] = {{a, POLLIN, 0}, {b, POLLIN, 0},
                            {block.resample, POLLIN, 0}, {fs.resample, POLLIN, 0},
                            {net.ethernet, POLLIN, 0}, {file.ethernet, POLLIN, 0},
                            {supervisor, POLLIN, 0}, {supervisor >= 0 ? serial : -1, POLLIN, 0}};
            require(poll(fds, 8, 0) >= 0, "proxy poll");
            if (fds[6].revents) {
                char selected;
                require(read(supervisor, &selected, 1) == 1 && (selected == 'B' || selected == 'F'),
                        "invalid platform FLR request");
                bool files = selected == 'F';
                reset(files, true);
                require((files ? file : net).drained(), "platform fence before MAC drain");
                require(write(supervisor, &selected, 1) == 1, "lost platform FLR completion");
            }
            if (fds[7].revents && !tidefs_provision_once(&provisioning)) {
                require(((cut_rebind_reply || cut_pair_reply) && !provisioning.retired[0] &&
                         c.net_online && c.file_online) ||
                        (cut_pair_install && provisioning.retired[0] && provisioning.retired[1] &&
                         !c.net_online && !c.file_online), "live serial command failed");
                return;
            }
            if (fds[4].revents) net.receive(false);
            if (net.withheld == 2 && !net.lose_block_commit)
                require(file.sync_returned, "no file sync before second loss");
            if (fds[5].revents) file.receive(true);
            if (net.withheld && !file.delayed_sync.empty()) file.send_frame(file.delayed_sync);
            if (fds[2].revents) block.rearm();
            if (fds[3].revents) fs.rearm();
            if (fds[0].revents && !block.handle(a, *this)) break;
            if (fds[1].revents && !fs.handle(b, *this)) break;
            for (int j = 0; j < 32; ++j) tick();
        }
        if (net.single_session) {
            require(block.interrupts && net.packets, "missing single-session block I/O");
            if (expect_unused_file) {
                require(!file.packets && hip.drained() && ordinary.drained(),
                        "unexpected file I/O in block-only boot");
            } else {
                require(fs.interrupts, "missing single-session file I/O");
            }
            if (expect_sparse_copy)
                require(file.saw_sparse_copy, "no 384 KiB FUSE_COPY_FILE_RANGE crossed the file link");
            if (expect_block_refusal)
                require(net.saw_block_refusal && net.saw_zeroout_refusal,
                        "missing terminal OUT or write-zeroes refusal on the block link");
            // Linux's driver unbind can leave ACKNOWLEDGE set. After
            // proxy disconnect, explicitly reset and drain each function
            // before certifying retirement and the owners' handback.
            if (file.lose_file_sync)
                require(saw_file_timeout && file.drained() && net.packets > block_at_fence,
                        "missing isolated filesystem timeout or later block I/O");
            if (bridge_loss) {
                require(saw_fence && file.packets > file_at_fence && net.sent.size() == 2 &&
                        net.sent[0] == net.sent[1] && net.sent[0][62] == 1 && net.sent[0][48] == 32,
                        "missing isolated timeout or original block write retry");
                // The bridge, not this model, dropped both replies. Release
                // the test scoreboard only after seeing the hardware fence.
                net.sent.clear();
            }
            if (net.lose_block_commit) {
                require(saw_fence && net.withheld == 2 && file.packets > file_at_fence,
                        "missing quorum block fence or later file I/O");
                cerr << "Observed block fence after two dropped committed quorum replies" << endl;
            }
            bool block_fault = bridge_loss || net.lose_block_commit;
            for (bool order : {false, true}) {
                bool files = order != (block_fault || cut_block_return);
                enable(this, 1u << files, false);
                reset(files, true);
                if (serial < 0) {
                    confirmed(tidefs_retire(&bus, files, 4096), "single-session test retirement");
                } else {
                    auto &port = files ? file : net;
                    require(port.drained(), "platform fence before MAC drain");
                    require(write(fences, files ? "F" : "B", 1) == 1, "lost platform fence");
                    bool accepted = tidefs_provision_once(&provisioning);
                    if (block_fault && !files) {
                        require(!accepted && !provisioning.retired[0] && refused_ambiguous_return,
                                "ambiguous block operation received clean retirement");
                    } else {
                        require(provisioning.retired[files], "serial command did not retire the selected device");
                    }
                    if (cut_retirement_reply) {
                        require(!accepted && !files && c.file_online, "bad retirement reply cut");
                        return;
                    }
                    require(accepted || (block_fault && !files), "serial retirement stopped");
                }
            }
        } else {
            require(file.grants == 3 && net.grants == 4, "missing driver replacement");
            require(net.disk_written >= 131072 && net.disk_flushed && net.disk_read >= 131072,
                    "missing disk filesystem traffic");
            cerr << "Disk filesystem block bytes written/remounted " << net.disk_written << '/'
                 << net.disk_read << endl;
            require(file.refusals >= 3, "missing inherited EROFS replies");
            require(file.full_write && file.full_read, "missing full-size FUSE transfer");
            require(resetting_file && c.file_fenced, "file session not retired on shutdown");
            require(block.interrupts && fs.interrupts && net.packets && file.packets,
                    "missing interrupt or storage traffic");
            require(volume.complete() && hip.complete() && ordinary.complete(), "DDR traffic");
            require(bar_count && bar_count == bar_replies, "lost BAR access");
            cerr << "BAR replies " << bar_replies << endl;
            cerr << "IRQ " << block.interrupts << '/' << fs.interrupts << ", MAC frames "
                 << net.packets << '/' << file.packets << ", DDR words " << volume.total << '/'
                 << ordinary.total << '/' << hip.total << endl;
            for (auto *port : {&block, &fs}) {
                require(port->reads && port->drains && port->drains <= port->writes, "missing DMA");
                cerr << "DMA function " << port->function << " reads/writes/drains "
                     << port->reads << '/' << port->writes << '/' << port->drains << endl;
            }
        }
        require(file.drained() && net.drained(), "MAC still active at shutdown");
        c.final();
        // A dropped simulator socket alone is not a clean handback.
        if (serial >= 0) {
            // Keep the MAC descriptors live while the manager consumes D
            // and returns. A broken broker cannot certify handback.
            uint8_t extra;
            require(recv(fences, &extra, 1, 0) == 0, "unexpected platform traffic after retirement");
            return;
        }
        net.drain(); file.drain();
        // Keep both frame descriptors open through handback. In particular
        // SOCK_SEQPACKET EOF must not race the control byte. boot.py also
        // requires a clean exit from each storage process.
        uint8_t extra;
        for (auto *port : {&net, &file})
            require(read(port->manager, &extra, 1) == 0, "unexpected final grant");
        if (!net.single_session)
            cerr << "PASSED identical terminal write retries on both MACs" << endl;
    }
};

#include "contention.h"

int main(int argc, char **argv) try {
    if (argc == 2 && string(argv[1]) == "--contention") {
        contention();
        return 0;
    }
    bool cut_retirement_reply = argc == 8 && string(argv[7]) == "--cut-retirement-reply";
    bool cut_rebind_reply = argc == 9 && string(argv[7]) == "--cut-rebind-reply";
    bool cut_pair_reply = argc == 9 && string(argv[7]) == "--cut-pair-reply";
    bool cut_pair_install = argc == 9 && string(argv[7]) == "--cut-pair-install";
    bool live_provision = cut_rebind_reply || cut_pair_reply || cut_pair_install ||
                          (argc == 9 && string(argv[7]) == "--replace");
    bool bridge_loss = argc == 8 && string(argv[7]) == "--bridge-loss";
    bool sparse_copy = argc == 8 && string(argv[7]) == "--sparse-copy";
    bool block_refusal = argc == 8 && string(argv[7]) == "--block-space-refusal";
    bool unused_file = argc == 8 && string(argv[7]) == "--block-only";
    bool file_sync_loss = argc == 8 && string(argv[7]) == "--file-sync-loss";
    bool block_commit_loss = argc == 8 && string(argv[7]) == "--quorum-block-loss";
    bool cut_block_return = argc == 8 && string(argv[7]) == "--quorum-block-lost-return";
    bool provision = file_sync_loss || block_commit_loss || cut_block_return || live_provision ||
                     cut_retirement_reply || bridge_loss || sparse_copy || block_refusal || unused_file ||
                     (argc == 8 && string(argv[7]) == "--provision");
    bool single_session = provision || (argc == 8 && string(argv[7]) == "--single-session");
    require(argc == 7 || single_session, "expected two PCI proxies, two MACs and two management streams");
    Board board;
    board.expect_sparse_copy = sparse_copy;
    board.expect_block_refusal = block_refusal;
    board.expect_unused_file = unused_file;
    board.file.lose_file_sync = file_sync_loss;
    board.net.lose_block_commit = block_commit_loss;
    board.net.single_session = board.file.single_session = single_session;
    board.net.connect(stoi(argv[3]), provision ? -1 : stoi(argv[5]));
    board.file.connect(stoi(argv[4]), provision ? -1 : stoi(argv[6]));
    if (provision) {
        board.bridge_loss = bridge_loss;
        board.cut_block_return = cut_block_return;
        board.cut_retirement_reply = cut_retirement_reply;
        board.cut_rebind_reply = cut_rebind_reply;
        board.cut_pair_reply = cut_pair_reply;
        board.cut_pair_install = cut_pair_install;
        if (live_provision) board.supervisor = stoi(argv[8]);
        board.serial = stoi(argv[5]);
        board.fences = stoi(argv[6]);
        board.cold_reset();
        require(write(board.fences, "R", 1) == 1, "lost management readiness");
        require(tidefs_provision_once(&board.provisioning) && board.provisioning.booted,
                "serial boot stopped");
    } else board.power_on();
    board.run(stoi(argv[1]), stoi(argv[2]));
    return 0;
} catch (const exception &e) {
    cerr << "card: " << e.what() << endl;
    return 1;
}
