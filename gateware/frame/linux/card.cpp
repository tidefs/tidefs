// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Clock the LiteX card with LiteDRAM and a DFI-level DDR3 model.
#include "Vtidefs_ddr_sim.h"
#include <algorithm>
#include <array>
#include <deque>
#include <cstdio>
#include <cstring>
#include <iostream>
#include <stdexcept>
#include <string>
#include <vector>

using Card = Vtidefs_ddr_sim;
using namespace std;

static void require(bool valid, const char *why) {
    if (!valid) throw runtime_error(why);
}

// The peer's text protocol puts the lowest wire lane last.
static vector<uint8_t> receive() {
    string kind, hex;
    cin >> kind >> hex;
    require(kind == "frame" && (hex.size() == 320 || hex.size() == 1344) &&
            hex.find_first_not_of("0123456789abcdef") == string::npos, "bad peer response");
    vector<uint8_t> frame;
    for (size_t i = hex.size(); i; i -= 2)
        frame.push_back(stoul(hex.substr(i-2, 2), nullptr, 16));
    return frame;
}

struct Mac {
    vector<uint8_t> request;
    deque<vector<uint8_t>> replies;
    size_t cursor = 0;
    unsigned packets = 0;

    bool drained() const { return request.empty() && replies.empty() && !cursor; }
    void transmit(const char *port, bool valid, bool ready, uint64_t data, unsigned keep, bool last) {
        require(valid || request.empty(), "gap in TX frame");
        if (!valid || !ready) return;
        require(keep == 255 && request.size() < 672, "bad TX lanes");
        for (int j = 0; j < 8; ++j) request.push_back(data >> (8*j));
        if (!last) return;
        require(request.size() == 160 || request.size() == 672, "short frame");
        // A disconnected MAC can still drain its client interface. Do not
        // send a test frame to a peer after the link has gone down.
        if (port) {
            cout << port << " valid ";
            for (auto i = request.rbegin(); i != request.rend(); ++i) printf("%02x", *i);
            cout << endl;
            require(replies.size() < 2, "too many pending MAC replies");
            replies.push_back(receive());
        } else require(request.size() == 672, "lost a partial write on link failure");
        request.clear();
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
    bool resetting_file = false;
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
        string name, id;
        cin >> name >> hex >> sectors >> generation[0] >> id;
        require(name == "attach" && id.size() == 40, "no block attachment");
        for (int i = 0; i < 5; ++i)
            serial[i] = stoul(id.substr(32-8*i, 8), nullptr, 16);
        cout << "mount 1" << endl;
        cin >> name >> generation[1];
        require(name == "mounted" && generation[1], "no file attachment");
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
        for (int i = 4; i < 12; ++i) program(start+i, files ? 0x64646464 : 0x73737373);
        program(start+12, 1);
        uint64_t seen = read_word(start+14);
        seen |= uint64_t(read_word(start+15)) << 32;
        require((read_word(31) & (2u << files)) && seen == generation[files] &&
                !(files ? c.file_fenced : c.net_fenced), "failed grant");
        (files ? c.file_online : c.net_online) = 1;
    }
    void power_on(uint32_t timeout = 16384) {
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
        program(30, 1);
        uint32_t unused;
        require(!manage(true, 0, 0, unused) && !manage(true, 8, 0, unused), "unlocked resource");
        program(32, 1);
        require(!manage(true, 44, 1, unused) && !manage(false, 36, 0, unused), "partial grant");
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
                net.transmit(c.net_online ? "packet" : nullptr, c.net_tx_valid, c.net_tx_ready,
                             c.net_tx_data, c.net_tx_keep, c.net_tx_last);
            if (edge == ft)
                file.transmit(c.file_online ? "file" : nullptr, c.file_tx_valid, c.file_tx_ready,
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
        require(!(c.net_online && c.net_fenced) && !(c.file_online && c.file_fenced && !resetting_file),
                "storage session fenced");
    }
    // Diskless test policy: obtain a fresh grant on the first driver
    // removal after I/O. There is no guest BAR for these controls.
    void replace(bool files) {
        (files ? c.file_online : c.net_online) = 0;
        uint32_t unused;
        // A status write acknowledges the access, not necessarily the drain.
        for (int i = 0; i < 100000; ++i)
            if (manage(true, files ? 61 : 45, 1, unused)) break;
        require((read_word(31) & 7) == (files ? 3 : 5), "isolated retirement");
        require((files ? file : net).drained(), "MAC still active at replacement");
        cout << (files ? "mount " : "bind ") << ++session[files] << endl;
        string name;
        cin >> name >> generation[files];
        require(name == (files ? "mounted" : "bound") && generation[files], "no new grant");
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
        bool released = write && at == 20 && n == 1 && value == 0 && (function ? file : net).packets;
        if (function && released) resetting_file = true;
        for (int i = 0; i < 128; ++i) {
            tick();
            if (!bar_done) continue;
            uint32_t answer = (result >> shift) & (UINT32_MAX >> (32-8*n));
            if (released && session[function] == 1) replace(function);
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
                            {block.resample, POLLIN, 0}, {fs.resample, POLLIN, 0}};
            require(poll(fds, 4, 0) >= 0, "proxy poll");
            if (fds[2].revents) block.rearm();
            if (fds[3].revents) fs.rearm();
            if (fds[0].revents && !block.handle(a, *this)) break;
            if (fds[1].revents && !fs.handle(b, *this)) break;
            for (int j = 0; j < 32; ++j) tick();
        }
        require(session[1] == 2 && session[0] == 2, "missing driver replacement");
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
        cout << "drained" << endl;
    }
};

#include "contention.h"

int main(int argc, char **argv) try {
    if (argc == 2 && string(argv[1]) == "--contention") {
        contention();
        return 0;
    }
    require(argc == 3, "expected two PCI proxy sockets");
    Board board;
    board.attach();
    board.power_on();
    board.run(stoi(argv[1]), stoi(argv[2]));
    return 0;
} catch (const exception &e) {
    cerr << "card: " << e.what() << endl;
    return 1;
}
