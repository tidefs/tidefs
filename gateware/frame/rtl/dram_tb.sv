// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Native-port boundary, not a DDR controller. Commands and their later
// data events can stall independently. No response tag, no read retry.
module dram_test;
  reg clk=0, cold_reset=1, flush=0, start_valid=0;
  reg [16:0] start_page;
  reg [127:0] start_tag;
  reg [687:0] manifest, expected;
  reg sink_valid=0, sink_last=0, source_ready=0, result_ready=0;
  reg [5:0] sink_bytes;
  reg [255:0] sink_data, rdata_data;
  reg cmd_ready=0, wdata_ready=0, rdata_valid=0;
  wire start_ready, sink_ready, source_valid, source_last, result_valid;
  wire [2:0] result_code;
  wire [127:0] owner;
  wire [255:0] source_data, wdata_data;
  wire cmd_valid, cmd_we, wdata_valid, rdata_ready;
  wire [23:0] cmd_addr;
  wire [31:0] wdata_we;
  tidefs_dram_frame dut(.*);

  reg [255:0] words[0:127], page[0:127];
  integer cases=0;
  localparam NORMAL=0, BURST=1, DAMAGED=2, CANCEL_STORE=3, CANCEL_LOAD=4, EARLY_LAST=5;
  task tick;
    begin #1; clk=1; #1; clk=0; #1; end
  endtask

  task automatic exercise(input integer size, input [2:0] code, input integer mode);
    integer cycles, sent, writes, stored, reads, replies, released, wait_result, delayed;
    reg [16:0] base;
    reg [127:0] tag;
    reg [24:0] pending;
    reg stalled, cancelled, finished;
    begin
      cycles=0; sent=0; writes=0; stored=0; reads=0; replies=0;
      released=0; wait_result=0; delayed=0; stalled=0; cancelled=0; finished=0;
      tag={64'h1234_5678_aaaa_bbbb, 32'h8000_0000, cases[31:0]};
      // Reuse the last legal page after every abort, without a cold reset.
      base=mode==NORMAL ? cases[16:0] : 17'h1ffff;
      start_valid=1; start_tag=tag; start_page=base; manifest=expected;
      #1; if (start_ready!==1) $fatal(1,"page not free before case %0d",cases);
      tick;
      start_valid=0; start_tag=~tag; start_page=~base; manifest=~expected;
      while (!finished && cycles<3000) begin
        cycles=cycles+1;
        // Force a stalled write proposal, or a full queue with one return
        // outstanding. Hold a replacement start up throughout the drain.
        flush=(mode==CANCEL_STORE && cycles==4) ||
              (mode==CANCEL_LOAD && replies==127 && delayed==0);
        if (flush) cancelled=1;
        start_valid=cancelled;
        if (mode==CANCEL_LOAD && replies==127) delayed=delayed+1;
        cmd_ready=mode==BURST || (mode==CANCEL_STORE ? cycles>9 : cycles%7!=2);
        wdata_ready=stored<writes && (mode==BURST || cycles%5!=1);
        rdata_valid=replies<reads && (mode==BURST || cycles%4!=3) &&
                    (mode!=CANCEL_LOAD || replies<127 || delayed>20);
        rdata_data=rdata_valid ? page[replies] : 'x;
        if ((mode==DAMAGED || mode==CANCEL_LOAD) && replies==127) rdata_data[255]=~rdata_data[255];
        sink_valid=!cancelled && sent<128 && (mode==BURST || cycles%11!=0);
        sink_data=sent<128 ? words[sent] : 'x;
        sink_last=(mode==EARLY_LAST && sent==4) || (sent==127 && size<=4096);
        sink_bytes=(sent==127 && size==4095) ? 31 : 32;
        source_ready=mode==BURST || cycles%5>1;
        result_ready=wait_result==4;
        #1;
        if (owner!==tag || rdata_ready!==1) $fatal(1,"lost owner or return capacity");
        if (start_ready!==0) $fatal(1,"reused a live page");
        if (cancelled && (source_valid || result_valid || sink_ready)) $fatal(1,"served cancelled client");
        if (stalled && (!cmd_valid || pending!=={cmd_we,cmd_addr})) $fatal(1,"changed stalled command");
        stalled=cmd_valid && !cmd_ready;
        pending={cmd_we,cmd_addr};
        if (wdata_valid!==(stored<writes)) $fatal(1,"write not available on demand");
        if (wdata_valid && (wdata_data!==words[stored] || wdata_we!==32'hffffffff))
          $fatal(1,"wrong write data at %0d",stored);
        if (cmd_valid) begin
          if (cmd_addr[23:7]!==base) $fatal(1,"page escaped");
          if (cmd_we) begin
            if (writes>=sent || cmd_addr[6:0]!==writes[6:0]) $fatal(1,"wrong write address");
            if (cmd_ready) writes=writes+1;
          end else begin
            if (stored!=128 || reads==128 || cmd_addr[6:0]!==reads[6:0]) $fatal(1,"wrong read address");
            if (cmd_ready) reads=reads+1;
          end
        end
        if (sink_valid && sink_ready) sent=sent+1;
        if (wdata_ready) begin page[stored]=wdata_data; stored=stored+1; end
        // Changing DDR after readback must not change the verified output.
        if (rdata_valid) page[replies]=~page[replies];
        if (rdata_valid) replies=replies+1;
        if (source_valid) begin
          if (code!=0 || replies!=128 || released>=128 || source_data!==words[released] ||
              source_last!==(released==127)) $fatal(1,"unverified or wrong output beat %0d",released);
          if (source_ready) released=released+1;
        end else if (source_data!==0 || source_last!==0) $fatal(1,"data escaped");
        if (result_valid) begin
          if (result_code!==code || stored!=writes || replies!=reads ||
              (code==0 && released!=128) || (code!=1 && replies!=128) ||
              (code==1 && reads!=0)) $fatal(1,"wrong result in case %0d: %0d",cases,result_code);
          wait_result=wait_result+1;
          finished=result_ready;
        end else if (wait_result!=0) $fatal(1,"lost held result");
        tick;
        if (cancelled && start_ready) begin
          if (stalled || stored!=writes || replies!=reads ||
              (mode==CANCEL_STORE && stored!=sent) || (mode==CANCEL_LOAD && replies!=128))
            $fatal(1,"released before drain");
          finished=1;
        end
      end
      if (!finished || ((mode==CANCEL_STORE || mode==CANCEL_LOAD) && !cancelled))
        $fatal(1,"stuck or missed cancellation, case %0d",cases);
      if (mode==BURST) $display("DDR burst: %0d cycles through held verdict",cycles);
      start_valid=0; sink_valid=0; rdata_valid=0; result_ready=0; flush=0;
      cases=cases+1;
    end
  endtask

  initial begin
    tick; cold_reset=0;
`include "dram.svh"
    $display("PASSED %0d LiteDRAM transactions",cases);
    $finish;
  end
endmodule
