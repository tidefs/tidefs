// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Clock the LiteX card with LiteDRAM and a DFI-level DDR3 model.
#include "Vtidefs_ddr_sim.h"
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
    array<uint32_t, 8> key{};
    vector<uint8_t> lost, saved;
    bool writing = false, retried = false, read_only = false;
    deque<vector<uint8_t>> sent;
    unsigned withheld = 0, grants = 0;
    uint64_t sync_id = 0;
    bool sync_returned = false;
    vector<uint8_t> delayed_sync;

    void connect(int frames, int control) {
        ethernet = frames;
        manager = control;
        int flags = fcntl(frames, F_GETFL);
        require(flags >= 0 && !fcntl(frames, F_SETFL, flags | O_NONBLOCK), "nonblocking MAC");
    }

    void grant(bool files, uint64_t &session, uint64_t &generation, uint64_t &sectors,
               array<uint32_t, 5> &serial) {
        bool initial = grants == 0;
        first_packet = packets;
        refusals = 0;
        // Test harness only: little-endian generation, sectors, serial, mode, session, key.
        uint8_t bytes[77];
        for (size_t i = 0; i < sizeof bytes;) {
            auto n = read(manager, bytes+i, sizeof bytes-i);
            require(n > 0, "lost management grant");
            i += n;
        }
        uint64_t next, size;
        memcpy(&next, bytes, 8);
        memcpy(&size, bytes+8, 8);
        require(next && next >= generation, "regressed attachment");
        generation = next;
        if (!files) {
            require(size && (initial || (sectors <= size && !memcmp(serial.data(), bytes+16, 20))),
                    "changed volume identity");
            sectors = size;
            memcpy(serial.data(), bytes+16, 20);
        }
        require(bytes[36] <= 1 && (!files || !bytes[36]), "bad access mode");
        read_only = bytes[36];
        uint64_t number;
        memcpy(&number, bytes+37, 8);
        require(number && (initial || number > session), "regressed session");
        session = number;
        require(memcmp(key.data(), bytes+45, 32), "reused session key");
        memcpy(key.data(), bytes+45, 32);
        ++grants;
    }
    void drain() const {
        require(drained() && retried && lost.empty(), "missing MAC retry or unfinished handback");
        require(write(manager, "D", 1) == 1, "lost handback");
    }
    // Guest syscalls can split. Measure the actual FUSE frames on the
    // ordinary lane, which has only one operation in flight at a time.
    bool reading = false, full_write = false, full_read = false;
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
        } else if (request.size() == 672 && request[20] == 'F' && !request[60] && !request[61] &&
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
            if (sync_id && reply[20] == 'F' && reply[62] == 0 &&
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
        if (demand) {
            require(valid && lanes == UINT32_MAX, "missing DDR store");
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
    bool resetting_file = false, saw_fence = false;
    unsigned file_at_fence = 0, block_at_fence = 0;
    Endpoint block{false}, fs{true};
    Mac net, file;
    static constexpr unsigned region = 511, base = region << 15;
    Ddr volume{base + 7*4096, 4096}, hip{base, 4224}, ordinary{base + 8192, 4224};

    uint64_t sectors = 16, generation[2] = {1, 1}, session[2] = {1, 1};
    array<uint32_t, 5> serial{};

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
    void attach() {
        net.grant(false, session[0], generation[0], sectors, serial);
        file.grant(true, session[1], generation[1], sectors, serial);
    }
    // One Wishbone Classic transaction. Sample the result before the
    // terminating edge. A rejected operation must not return any data.
    bool manage(bool write, unsigned address, uint32_t data, uint32_t &result) {
        c.mgmt_adr = address; c.mgmt_we = write; c.mgmt_dat_w = data;
        c.mgmt_cyc = c.mgmt_stb = 1;
        tick();
        require(c.mgmt_ack != c.mgmt_err, "missing or ambiguous Wishbone response");
        bool accepted = c.mgmt_ack;
        result = c.mgmt_dat_r;
        if (write || !accepted) require(!result, "management data leak");
        tick();
        c.mgmt_cyc = c.mgmt_stb = 0;
        c.mgmt_dat_w = 0;
        return accepted;
    }
    void program(unsigned word, uint32_t value) {
        uint32_t unused;
        if (!manage(true, word, value, unused))
            throw runtime_error("management write refused at word " + to_string(word));
    }
    uint32_t read_word(unsigned word) {
        uint32_t value;
        require(manage(false, word, 0, value), "management read refused");
        return value;
    }
    void install(bool files) {
        unsigned start = files ? 48 : 32;
        program(start, session[files]); program(start+1, session[files] >> 32);
        program(start+2, generation[files]); program(start+3, generation[files] >> 32);
        auto &port = files ? file : net;
        for (int i = 0; i < 8; ++i) program(start+4+i, port.manager < 0 ? 1 : port.key[i]);
        if (!files) {
            program(44, sectors);
            program(45, sectors >> 32);
        }
        program(files ? 60 : 46, port.read_only ? 2 : 1);
        uint64_t seen = read_word(start+14);
        seen |= uint64_t(read_word(start+15)) << 32;
        require((read_word(31) & (2u << files)) && seen == generation[files] &&
                !(files ? c.file_fenced : c.net_fenced), "failed grant");
        (files ? c.file_online : c.net_online) = 1;
    }
    void power_on(uint32_t timeout = 32768) {
        c.net_online = c.file_online = 0;
        c.bar_reply_ready = 1;
        c.net_tx_reset = c.net_rx_reset = c.file_tx_reset = c.file_rx_reset = c.cold_reset = c.pcie_reset = 1;
        for (int level : {0, 1, 0}) {
            c.net_tx_clk = c.net_rx_clk = c.file_tx_clk = c.file_rx_clk = c.clk = c.pcie_clk = level;
            c.eval();
        }
        c.net_tx_reset = c.net_rx_reset = c.file_tx_reset = c.file_rx_reset = c.cold_reset = c.pcie_reset = 0;
        require(read_word(31) == 0, "attachment survived cold reset");
        program(0, region); program(1, sectors); program(2, sectors >> 32);
        for (int i = 0; i < 5; ++i) program(3+i, serial[i]);
        for (unsigned a : {8, 12}) {
            program(a, Endpoint::first); program(a+1, 0);
            program(a+2, Endpoint::limit); program(a+3, 0);
        }
        for (unsigned f : {0, 1}) {
            unsigned m = 16+7*f;
            program(m, 2); program(m+1, 0x100+0x200*f);
            program(m+2, 2); program(m+3, 0x200+0x200*f);
            program(m+4, 0x42+f); program(m+5, 0); program(m+6, timeout);
        }
        // A full-width tag has no trailing NUL in device configuration.
        constexpr char tag[] = "cardfs-parent-home-01-lab-0123456789";
        static_assert(sizeof tag == 37);
        for (unsigned i = 0; i < 9; ++i) {
            uint32_t word;
            memcpy(&word, tag+4*i, 4);
            program(64+i, word);
        }
        program(30, 1);
        uint32_t unused;
        require(!manage(true, 0, 0, unused) && !manage(true, 8, 0, unused), "unlocked resource");
        program(32, 1);
        require(!manage(true, 46, 1, unused) && !manage(false, 36, 0, unused), "partial grant");
        install(false); install(true);
        require((read_word(31) & 7) == 7, "missing initial grant");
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
        require(c.ddr_wdata_ready + c.hip_ddr_wdata_ready + c.fs_ddr_wdata_ready <= 1 &&
                c.ddr_rdata_valid + c.hip_ddr_rdata_valid + c.fs_ddr_rdata_valid <= 1,
                "shared DDR bus has two owners");
#define DDR(model, p) model.check(c.p##_cmd_valid, c.p##_cmd_ready, c.p##_cmd_we, c.p##_cmd_addr, \
        c.p##_wdata_valid, c.p##_wdata_ready, c.p##_wdata_we, c.p##_wdata_data, \
        c.p##_rdata_valid, c.p##_rdata_ready, c.p##_rdata_data)
        DDR(volume, ddr); DDR(hip, hip_ddr); DDR(ordinary, fs_ddr);
#undef DDR
        c.clk = 1; c.eval();
        require(!(c.file_online && c.file_fenced && !resetting_file), "filesystem fenced");
        if (c.net_online && c.net_fenced) {
            require(net.grants == 1 && net.withheld == 2, "unexpected volume fence");
            if (!saw_fence) {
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
        (files ? c.file_online : c.net_online) = 0;
        uint32_t unused;
        // A status write acknowledges the access, not necessarily the drain.
        for (int i = 0; i < 100000; ++i)
            if (manage(true, files ? 61 : 47, 1, unused)) break;
        require((read_word(31) & 7) == (files ? 3 : 5), "isolated retirement");
        require((files ? file : net).drained(), "MAC still active at replacement");
        auto &port = files ? file : net;
        if (files && file.grants == 2) require(file.refusals >= 3, "missing restricted EROFS replies");
        port.drain();
        port.grant(files, session[files], generation[files], sectors, serial);
        install(files);
        if (files) resetting_file = false;
        cerr << "Replaced " << (files ? "file" : "block") << " session " << session[files] << endl;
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
            if (released && port.grants < (function ? 3 : 4)) replace(function);
            if (!write && at == 0x200) require(!(answer & 2), "queue needs reset");
            return answer;
        }
        throw runtime_error("BAR timeout");
    }
    void reset(bool function) {
        require(!function || !file.packets, "unexpected live function reset");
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
                            {net.ethernet, POLLIN, 0}, {file.ethernet, POLLIN, 0}};
            require(poll(fds, 6, 0) >= 0, "proxy poll");
            if (fds[4].revents) net.receive(false);
            if (net.withheld == 2) require(file.sync_returned, "no file sync before second loss");
            if (fds[5].revents) file.receive(true);
            if (net.withheld && !file.delayed_sync.empty()) file.send_frame(file.delayed_sync);
            if (fds[2].revents) block.rearm();
            if (fds[3].revents) fs.rearm();
            if (fds[0].revents && !block.handle(a, *this)) break;
            if (fds[1].revents && !fs.handle(b, *this)) break;
            for (int j = 0; j < 32; ++j) tick();
        }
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
        require(file.drained() && net.drained(), "MAC still active at shutdown");
        c.final();
        // A dropped simulator socket alone is not a clean handback.
        net.drain(); file.drain();
        // Keep both frame descriptors open through handback. In particular
        // SOCK_SEQPACKET EOF must not race the control byte. boot.py also
        // requires a clean exit from each storage process.
        uint8_t extra;
        for (auto *port : {&net, &file})
            require(read(port->manager, &extra, 1) == 0, "unexpected final grant");
        cerr << "PASSED identical terminal write retries on both MACs" << endl;
    }
};

#include "contention.h"

int main(int argc, char **argv) try {
    if (argc == 2 && string(argv[1]) == "--contention") {
        contention();
        return 0;
    }
    require(argc == 7, "expected two PCI proxies, two MACs and two management streams");
    Board board;
    board.net.connect(stoi(argv[3]), stoi(argv[5]));
    board.file.connect(stoi(argv[4]), stoi(argv[6]));
    board.attach();
    board.power_on();
    board.run(stoi(argv[1]), stoi(argv[2]));
    return 0;
} catch (const exception &e) {
    cerr << "card: " << e.what() << endl;
    return 1;
}
