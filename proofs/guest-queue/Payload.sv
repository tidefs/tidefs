// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// An untagged native memory port. One write offer owns its word through
// demand. A read burst reserves its whole return bank before the first offer.
module payload_step(input clk, cold_reset, cancel, start, file_frame, input [12:0] words,
    input packed_valid, cmd_ready, wdata_ready, rdata_valid,
    input hash_idle, hash_ready, hash_done, digest_match, release_bank,
    output invariant, transition);
    wire idle, consume, cmd_valid, cmd_we, wdata_valid, capture, checked_ok, failed;
    wire hash_start, hash_valid, hash_take, padding, checking;
    wire [12:0] count, issued, served, cursor;
    wire [3:0] phase;
    wire dropped;
    tidefs_payload_control dut(.*);
    localparam IDLE=0, START=1, WORD=2, OFFER=3, STORE=4, DIGEST=5,
               LOAD=6, GOOD=7, BAD=8;
    wire stopping = cancel || dropped;
    wire busy = phase==OFFER || phase==STORE || phase==LOAD;
    wire live = !cold_reset && !stopping;
    wire full = issued==count && served==count;
    wire command = cmd_valid && cmd_ready;
    wire data = wdata_valid && wdata_ready;
    wire take = hash_valid && hash_ready;
    wire end_page = cursor[6:0]==0 && cursor>=count;
    wire real_word = cursor<count;
    assign invariant = phase<=BAD && idle==(phase==IDLE) &&
        issued<=count && served<=issued && count<=4224 && cursor<=4224 &&
        (phase==IDLE ? count==0 && !checking && !dropped && cursor==0 : count>0) &&
        (!dropped || busy) &&
        (phase!=START || (cursor[6:0]==0 && real_word)) &&
        (phase!=WORD || cursor<4224) && (phase!=DIGEST || (cursor!=0 && cursor[6:0]==0)) &&
        (!checking || (phase!=OFFER && phase!=STORE && phase!=LOAD && full)) &&
        (checking || phase==LOAD || (served==(real_word ? cursor : count))) &&
        (phase!=LOAD || cursor==0) &&
        (phase!=OFFER || (real_word && issued==served)) &&
        (phase!=STORE || (real_word && issued==served+1)) &&
        (phase==LOAD || phase==STORE || issued==served) &&
        (phase!=GOOD || (checking && end_page)) && (phase!=BAD || checking) &&
        checked_ok==(live && phase==GOOD) && failed==(live && phase==BAD) &&
        cmd_valid==(!cold_reset && (phase==OFFER || (phase==LOAD && issued<count))) &&
        cmd_we==(phase==OFFER || phase==STORE) &&
        wdata_valid==(!cold_reset && phase==STORE) &&
        capture==(!cold_reset && phase==LOAD && served<issued && rdata_valid) &&
        consume==data && hash_start==(live && phase==START && hash_idle) &&
        hash_valid==(live && phase==WORD && (checking || !real_word || packed_valid)) &&
        hash_take==(live && phase==DIGEST && hash_done) && padding==!real_word;
    // Independent event scoreboard. A page may advance only on a hash
    // verdict. A failed comparison terminates the pass. On cancellation
    // there is no new owner until the issued and held traffic has drained.
    reg [3:0] next;
    reg [12:0] limit, next_issued, next_served, next_cursor;
    reg stopped, check_pass;
    wire drained = !busy || data || (phase==LOAD && full);
    wire clear = cold_reset || (stopping && drained) ||
                 (release_bank && (phase==GOOD || phase==BAD));
    always @(posedge clk) begin
        next<=phase; stopped<=stopping; check_pass<=checking;
        limit<=count; next_cursor<=cursor;
        next_issued<=issued+command; next_served<=served+(capture || data);
        if (clear) begin
            next<=IDLE; limit<=0; next_cursor<=0; next_issued<=0; next_served<=0;
            check_pass<=0; stopped<=0;
        end else if (data || (take && (checking || padding))) begin
            next<=cursor[6:0]==127 ? DIGEST : WORD;
            next_cursor<=cursor+1;
        end else case (phase)
            IDLE: if (start && words>0 && words<=(file_frame ? 4224 : 4096)) begin limit<=words; next<=START; end
            START: if (hash_idle) next<=WORD;
            WORD: if (take) next<=OFFER;
            OFFER: if (command) next<=STORE;
            DIGEST: if (hash_done) begin
                if (checking && !digest_match) next<=BAD;
                else if (!end_page) next<=START;
                else if (checking) next<=GOOD;
                else begin next<=LOAD; next_cursor<=0; next_issued<=0; next_served<=0; end
            end
            LOAD: if (full) begin next<=START; check_pass<=1; end
        endcase
    end
    assign transition = phase==next && count==limit && cursor==next_cursor &&
        issued==next_issued && served==next_served && dropped==stopped && checking==check_pass;
endmodule

// Storage commands for writes and queue replies for reads can cross the
// staging boundary only after successful readback of the complete extent.
module volume_step(input clk, cold_reset, cancel, input [2:0] op,
    input request, input word_last, start_ready, verified, damaged, source_last,
    input offer_ready, sent, response, matched, read_ok, accept_result,
    output invariant, transition);
    wire [3:0] phase;
    wire idle, admit, start, write_input, read_input, offer, transmit, receive, premature;
    wire pass_result, local_result, local_ok, deliver, release_bank;
    tidefs_volume_control dut(.*);
    localparam IDLE=0, WRITE=1, TEST=2, ISSUE=3, SEND=4, WAIT_RESULT=5,
               READ=6, CHECK=7, DATA=8;
    wire live = !cold_reset && !cancel;
    wire valid = verified && !damaged;
    wire take = receive && response && matched;
    wire sending = phase==SEND || phase==READ;
    wire fetch = phase==ISSUE && offer && offer_ready && op==0;
    wire forward = (phase==CHECK && (damaged || valid)) || (phase==TEST && damaged);
    assign invariant = phase<=DATA && idle==(phase==IDLE) &&
        admit==(live && idle && start_ready) &&
        start==(live && ((idle && request && start_ready && op==1) || fetch)) &&
        write_input==(live && phase==WRITE) && read_input==(live && phase==READ) &&
        offer==(live && phase==ISSUE && (op==1 ? valid : start_ready)) &&
        transmit==(live && phase==SEND && valid) &&
        receive==(live && (phase==WAIT_RESULT || sending) && accept_result) &&
        premature==(sending && take) && pass_result==(take && !(phase==WAIT_RESULT && op==0 && read_ok)) &&
        local_result==(live && forward) && local_ok==(live && phase==CHECK && valid) &&
        deliver==(live && phase==DATA && valid) &&
        release_bank==(live && ((phase==SEND && sent && valid) ||
            (phase==DATA && source_last && valid) || (forward && damaged && accept_result)));
    reg [3:0] next;
    always @(posedge clk) begin
        next<=phase;
        if (!live) next<=IDLE;
        else case(phase)
            IDLE: if (request && start_ready) next<=op==1 ? WRITE : ISSUE;
            WRITE: if (word_last) next<=TEST;
            TEST: if (valid) next<=ISSUE; else if (damaged && accept_result) next<=IDLE;
            ISSUE: if (offer && offer_ready) next<=op==1 ? SEND : op==0 ? READ : WAIT_RESULT;
            SEND: if (take) next<=IDLE; else if (valid && sent) next<=WAIT_RESULT;
            WAIT_RESULT: if (take) next<=op==0 && read_ok ? CHECK : IDLE;
            READ: if (take) next<=IDLE; else if (word_last) next<=WAIT_RESULT;
            CHECK: if (accept_result && (valid || damaged)) next<=valid ? DATA : IDLE;
            DATA: if (valid && source_last) next<=IDLE;
        endcase
    end
    assign transition = phase==next;
endmodule

// Independent word offsets in a reserved MiB. Keep an extra bit so that
// wrapping in the final region cannot turn an escaped address into a pass.
module ddr_partition(input [8:0] region, input [12:0] priority_index, ordinary_index,
    input [11:0] block_index, output invariant);
    wire [10:0] hip, fs;
    wire [11:0] blk;
    tidefs_ddr_layout dut(.*);
    wire [24:0] base = {1'b0,region,15'd0};
    wire [24:0] p = {1'b0,hip,priority_index};
    wire [24:0] f = {1'b0,fs,ordinary_index};
    wire [24:0] b = {1'b0,blk,block_index};
    // Two 256-bit words share a converted 512-bit beat. Even at
    // the boundary of each queue reservation that beat has one owner.
    wire [23:0] bp = p >> 1, bf = f >> 1, bb = b >> 1;
    assign invariant = priority_index>=4224 || ordinary_index>=4224 ||
        (p==base+priority_index && f==base+8192+ordinary_index && b==base+28672+block_index &&
         base<=p && p<f && f<b && b<base+32768 && !p[24] && !f[24] && !b[24] && bp<bf && bf<bb);
endmodule
