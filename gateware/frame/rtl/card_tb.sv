// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Decoded endpoint, host memory and independent MAC links to the two file-backed owners.
module file_ddr #(parameter [1:0] SLOT=0) (
    input clk, cold_reset, hold, damage, input [8:0] region,
    input cmd_valid, cmd_we, input [23:0] cmd_addr, output cmd_ready,
    input wdata_valid, input [255:0] wdata_data, input [31:0] wdata_we, output wdata_ready,
    output rdata_valid, output [255:0] rdata_data, input rdata_ready);
  reg [255:0] memory[0:31];
  integer issued=0, stored=0, reads=0, returned=0, passes=0;
  assign cmd_ready=1;
  assign wdata_ready=issued>stored;
  assign rdata_valid=!hold && reads>returned;
  assign rdata_data=memory[returned] ^ (damage && returned+1==stored ? 256'b1 : 0);
  always @(posedge clk) if(!cold_reset) begin
    if(!rdata_ready || wdata_valid!==wdata_ready) $fatal(1,"file DDR reservation");
    if(cmd_valid) begin
      if(cmd_addr!=={region,SLOT,13'b0}+(cmd_we ? issued : reads)) $fatal(1,"file DDR address");
      if(cmd_we) begin
        if(issued==32 || reads!=0) $fatal(1,"file write bounds");
        issued<=issued+1;
      end else begin
        if(reads>=stored || stored!=issued) $fatal(1,"unowned file read");
        reads<=reads+1;
      end
    end
    if(wdata_valid) begin
      if(wdata_we!=='1) $fatal(1,"file DDR write mask");
      memory[stored]<=wdata_data; stored<=stored+1;
    end
    if(rdata_valid) begin
      memory[returned]<=~memory[returned]; returned<=returned+1;
      if(returned+1==stored) begin
        issued<=0; stored<=0; reads<=0; returned<=0; passes<=passes+1;
      end
    end
  end
endmodule

module card_test;
  reg clk=0, cold_reset=1, bar_valid=0, bar_write=0, bar_function=0;
  reg [11:0] bar_address=0;
  reg [3:0] bar_enable=0;
  reg [31:0] bar_data=0;
  wire [31:0] bar_result;
  localparam [63:0] BASE=64'h180000000;
  reg [63:0] blk_base=BASE, blk_limit=BASE+4096, fs_base=BASE+4096, fs_limit=BASE+12288;
  reg [63:0] sectors;
  reg blk_flr=0, fs_flr=0;
  wire blk_irq, fs_irq, blk_reset_done, fs_reset_done, flush_negotiated;
  wire [2:0] offer, writing;
  wire [63:0] address[0:2];
  wire [4:0] size[0:2];
  wire [127:0] data[0:2];
  reg [2:0] ack=0, hold_dma=0;
  reg [127:0] response[0:2];
  reg [159:0] vol_serial;
  wire [47:0] net_mac_local=48'h010000000002, net_mac_peer=48'h020000000002;
  wire [63:0] net_attachment=64'h42;
  wire [63:0] net_generation;
  reg [63:0] net_session=1, net_minimum_generation;
  wire [255:0] net_key={32{8'h73}};
  reg [31:0] net_timeout=1024;
  reg net_online=1, net_tx_ready=0, net_rx_valid=0, net_rx_last=0, net_rx_good=1;
  reg [7:0] net_rx_keep=255;
  reg [63:0] net_rx_data;
  wire net_fenced, net_tx_valid, net_tx_last;
  wire [63:0] net_tx_data;
  wire [7:0] net_tx_keep;
  reg [64:0] tx_held;
  reg tx_stalled=0;
  wire [8:0] ddr_region=9'h1ff;
  wire [11:0] ddr_extent={ddr_region,3'd7};
  wire ddr_cmd_valid, ddr_cmd_we, ddr_wdata_valid, ddr_rdata_ready;
  wire [23:0] ddr_cmd_addr;
  wire [255:0] ddr_wdata_data;
  wire [31:0] ddr_wdata_we;
  reg ddr_cmd_ready=0, ddr_wdata_ready=0, ddr_rdata_valid=0;
  reg [255:0] ddr_rdata_data, memory[0:31];
  function automatic [7:0] wire_byte(input integer i);
    wire_byte=(i*13+1+(i/512)*37)&255;
  endfunction
  integer issued=0, stored=0, reads=0, returned=0, passes=0;
  reg corrupt=0, hold_return=0, stalled=0;
  reg [24:0] held;
  reg [8*1480-1:0] line;
  integer extent_words=16;
  wire [47:0] file_mac_local=48'h030000000002, file_mac_peer=48'h040000000002;
  wire [63:0] file_attachment=64'h43;
  reg [63:0] file_session=0, file_minimum_generation;
  wire [255:0] file_key={32{8'h64}};
  reg [31:0] file_timeout=4096;
  reg file_online=0, file_tx_ready=0, file_rx_valid=0, file_rx_last=0, file_rx_good=1;
  wire [7:0] file_rx_keep=255;
  reg [63:0] file_rx_data;
  wire file_fenced, file_tx_valid, file_tx_last;
  wire [63:0] file_tx_data;
  wire [7:0] file_tx_keep;
  reg [64:0] file_held;
  reg file_stalled=0, file_hold=0, file_damage=0, expect_refusal=0;
`define MEMORY(p,slot,stall,fault) \
  wire p``_cmd_valid, p``_cmd_ready, p``_cmd_we, p``_wdata_valid, p``_wdata_ready; \
  wire p``_rdata_valid, p``_rdata_ready; \
  wire [23:0] p``_cmd_addr; \
  wire [255:0] p``_wdata_data, p``_rdata_data; \
  wire [31:0] p``_wdata_we; \
  file_ddr #(slot) p(clk,cold_reset,stall,fault,ddr_region, \
     p``_cmd_valid,p``_cmd_we,p``_cmd_addr,p``_cmd_ready, \
     p``_wdata_valid,p``_wdata_data,p``_wdata_we,p``_wdata_ready, \
     p``_rdata_valid,p``_rdata_data,p``_rdata_ready);
  `MEMORY(hip_ddr,0,1'b0,1'b0)
  `MEMORY(fs_ddr,1,file_hold,file_damage)
`undef MEMORY
`define DMA(p,i) \
  .p``_dma_valid(offer[i]), .p``_dma_write(writing[i]), .p``_dma_ready(1'b1), \
  .p``_dma_address(address[i]), .p``_dma_size(size[i]), .p``_dma_data(data[i]), \
  .p``_ack_valid(ack[i]), .p``_ack_failed(1'b0), .p``_ack_data(response[i])
  // Keep the directed fault edges aligned. The Linux and standalone
  // bridge tests exercise independent clock edges and rates.
  wire net_tx_reset=cold_reset, net_rx_reset=cold_reset;
  wire file_tx_reset=cold_reset, file_rx_reset=cold_reset;
  wire net_rx_drop, file_rx_drop;
  tidefs_virtio_card dut(.net_tx_clk(clk), .net_rx_clk(clk), .file_tx_clk(clk),
                         .file_rx_clk(clk), `DMA(blk,0), `DMA(hip,1), `DMA(fs,2), .*);
`undef DMA

  reg [7:0] ram[0:12287];
  reg [2:0] pending=0, store, admitted=0;
  reg [127:0] value[0:2];
  integer offset[0:2], count[0:2], releases[0:2];
  integer resets=0, cycles=0;
  task tick;
    integer q,j,a;
    begin
      cycles=cycles+1;
      if(cycles>150000) $fatal(1,"card timeout DDR %0d/%0d %0d/%0d",stored,issued,returned,reads);
      ddr_cmd_ready=cycles%5!=1;
      ddr_wdata_ready=stored<issued && cycles%4!=3;
      ddr_rdata_valid=returned<reads && cycles%3!=2 && !(hold_return && returned==extent_words-1);
      ddr_rdata_data=ddr_rdata_valid ? memory[returned] : 'x;
      if(corrupt && returned==extent_words-1) ddr_rdata_data[255]=~ddr_rdata_data[255];
      ack=pending & ~hold_dma;
      for(q=0;q<3;q=q+1) if(ack[q]) begin
        a=offset[q]; response[q]=0;
        for(j=0;j<count[q];j=j+1) begin
          if(store[q]) ram[a+j]=value[q][8*j+:8];
          else response[q][8*j+:8]=ram[a+j];
        end
        if(store[q] && a%4096==514) releases[q]=releases[q]+1;
      end
      #1;
      if(!cold_reset) begin
        if(!ddr_rdata_ready || ddr_wdata_valid!==(stored<issued)) $fatal(1,"unserved native data");
        if(stalled && (!ddr_cmd_valid || {ddr_cmd_we,ddr_cmd_addr}!==held)) $fatal(1,"lost DDR offer");
        stalled=ddr_cmd_valid && !ddr_cmd_ready; held={ddr_cmd_we,ddr_cmd_addr};
        if(ddr_wdata_valid && ddr_wdata_ready) begin
          if(ddr_wdata_we!=='1) $fatal(1,"short DDR word");
          for(j=0;j<32;j=j+1)
            if(ddr_wdata_data[8*j+:8]!==wire_byte(32*stored+j)) $fatal(1,"DDR input at %0d:%0d",stored,j);
          memory[stored]=ddr_wdata_data; stored=stored+1;
        end
        if(ddr_rdata_valid) begin
          memory[returned]=~memory[returned]; // never reread after verification
          returned=returned+1;
          if(returned==extent_words) begin
            issued=0; stored=0; reads=0; returned=0; passes=passes+1;
          end
        end
        if(ddr_cmd_valid && ddr_cmd_ready) begin
          if(ddr_cmd_addr!=={ddr_extent,12'b0}+(ddr_cmd_we ? issued : reads)) $fatal(1,"DDR address");
          if(ddr_cmd_we) begin
            if(issued==extent_words || reads!=0) $fatal(1,"unreserved write");
            issued=issued+1;
          end else begin
            if(stored!=extent_words || reads==extent_words) $fatal(1,"unreserved read");
            reads=reads+1;
          end
        end
      end
      if(blk_reset_done) begin
        if(stalled || issued!=stored || returned!=reads) $fatal(1,"DDR reuse before drain");
        if(pending[0] || net_tx_valid) $fatal(1,"reset acknowledged before drain");
        resets=resets+1;
      end
      for(q=0;q<3;q=q+1) begin
        if(offer[q]) begin
          a=address[q]-BASE;
          if(pending[q] || !admitted[q] || address[q]<BASE+4096*q ||
             address[q]+size[q]>BASE+4096*(q+1) || size[q]==0 || size[q]>16)
            $fatal(1,"unowned DMA queue %0d addr %h",q,address[q]);
          offset[q]=a; count[q]=size[q]; value[q]=data[q]; store[q]=writing[q];
        end
      end
      if(expect_refusal && offer[2] && writing[2]) $fatal(1,"file fault leaked guest bytes");
      if(file_stalled && (!file_tx_valid || {file_tx_last,file_tx_data}!==file_held))
        $fatal(1,"changed stalled file frame");
      file_stalled=file_tx_valid && !file_tx_ready;
      file_held={file_tx_last,file_tx_data};
      if(tx_stalled && (!net_tx_valid || {net_tx_last,net_tx_data}!==tx_held))
        $fatal(1,"changed stalled TX");
      tx_stalled=net_tx_valid && !net_tx_ready;
      tx_held={net_tx_last,net_tx_data};
      pending=cold_reset ? 0 : (pending & ~ack) | offer;
      clk=1;
      #1; clk=0; ack=0; #1;
    end
  endtask
  task wr(input bit f, input [11:0] a, input [3:0] be, input [31:0] d);
    begin
      bar_function=f; bar_address=a; bar_enable=be; bar_data=d;
      bar_valid=1; bar_write=1; tick; bar_valid=0; bar_write=0;
    end
  endtask
  task rd(input bit f, input [11:0] a, input [31:0] expected);
    begin
      bar_function=f; bar_address=a; bar_enable=15; bar_valid=1; #1;
      if(bar_result!==expected) $fatal(1,"function %0d BAR %h: got %h want %h",f,a,bar_result,expected);
      tick; bar_valid=0;
    end
  endtask
  reg enable_flush=1;
  task negotiate(input bit f);
    begin
      wr(f,20,1,1); wr(f,20,1,3); rd(f,16,f?32'h2ffff:32'h1ffff);
      rd(f,4,f?0:32'h206); wr(f,0,15,1); rd(f,4,19);
      wr(f,0,15,2); rd(f,4,0);
      wr(f,12,15,f?0:enable_flush?32'h206:6); wr(f,8,15,1); wr(f,12,15,19);
      wr(f,20,1,11); rd(f,20,11);
      wr(f,12,15,0); rd(f,12,19); // sealed at FEATURES_OK
      wr(f,20,1,15); rd(f,20,11); // cannot run unconfigured
    end
  endtask
  task ring(input bit f, input integer number, input integer page);
    integer i;
    reg [63:0] ptr;
    begin
      wr(f,20,12,number<<16); rd(f,24,32'hffff0040);
      wr(f,24,3,3); wr(f,28,3,1); rd(f,28,number<<16);
      wr(f,24,3,8);
      for(i=0;i<3;i=i+1) begin
        ptr=BASE+page*4096+i*256;
        wr(f,32+i*8,15,ptr[31:0]); wr(f,36+i*8,15,ptr[63:32]);
      end
      wr(f,28,3,1); rd(f,28,(number<<16)+1);
      wr(f,32,15,0); rd(f,32,BASE+page*4096); // immutable once enabled
    end
  endtask
  task put(input integer address, input integer len, input [127:0] d);
    integer k;
    begin for(k=0;k<len;k=k+1) ram[address+k]=d[8*k+:8]; end
  endtask
  integer block_status, read_grant;
  task setup(input integer q);
    integer a,j;
    begin
      a=q*4096; releases[q]=0;
      for(j=0;j<4096;j=j+1) ram[a+j]=0;
      put(a+258,2,1); put(a,8,BASE+a+768);
      put(a+8,4,q==0 ? 16 : 7);
      if(q==0) begin
        block_status=1024; read_grant=0;
        put(a+768,4,4); // FLUSH
        put(a+12,4,32'h10001); put(a+16,8,BASE+1024);
        put(a+24,4,1); put(a+28,2,2); ram[block_status]=8'hff;
      end else begin
        put(a+258,2,0);
        put(a+12,4,32'h10001); put(a+16,8,BASE+a+775);
        if(q==1) begin
          put(a+768,4,48); put(a+772,4,2); put(a+808,8,1);
          put(a+24,4,41);
        end else begin
          put(a+28,4,32'h20001); put(a+32,8,BASE+a+2048);
          put(a+40,4,5); put(a+44,4,32'h30003);
          put(a+48,8,BASE+a+2064); put(a+60,4,2);
        end
      end
    end
  endtask
  // Split at seven bytes so storage beats and guest segments don't align.
  task post(input integer kind, input [63:0] sector, input integer n, input bit write);
    integer j;
    begin
      put(768,4,kind); put(776,8,sector);
      block_status=1024; read_grant=write ? 0 : n;
      for(j=0;j<n;j=j+1) ram[1280+j]=write ? wire_byte(j) : 'hcd;
      // Retain the original layout for two-sector transfers. For smaller
      // requests, gather three disjoint pieces and share framing with data.
      put(8,4,16);
      if(n==1024) begin
        put(16,8,BASE+1280); put(24,4,7); put(28,4,write?'h20001:'h20003);
        put(32,8,BASE+1287); put(40,4,n-7); put(44,4,write?'h30001:'h30003);
        put(48,8,BASE+1024); put(56,4,1); put(60,2,2);
      end else if(n!=0) begin
        put(8,4,3); put(16,8,BASE+800); put(24,4,4); put(28,4,'h20001);
        for(j=0;j<4;j=j+1) ram[800+j]=ram[771+j];
        for(j=0;j<9;j=j+1) ram[1271+j]=ram[775+j];
        put(32,8,BASE+1271); put(40,4,write ? 16 : 9); put(44,4,'h30001);
        if(write) begin
          put(48,8,BASE+1287); put(56,4,n-7); put(60,4,'h40001);
          put(64,8,BASE+1024); put(72,4,1); put(76,4,2);
        end else begin
          block_status=1280+n;
          put(48,8,BASE+1280); put(56,4,7); put(60,4,'h40003);
          put(64,8,BASE+1287); put(72,4,n-7+1); put(76,4,2);
        end
      end else begin
        put(16,8,BASE+1024); put(24,4,1); put(28,4,2);
      end
      ram[block_status]='hff;
      put(258,2,releases[0]+1); wr(0,'h100,3,0);
    end
  endtask
  task check_local(input integer kind, input [63:0] sector, input integer n, input bit write,
                   input integer code, input integer returned);
    begin
      post(kind,sector,n,write);
      complete_block(code,returned);
      $display("local %d %d %d %d %d %d %d",kind,sector,write?n:0,write?0:n,
               flush_negotiated,ram[block_status],returned);
    end
  endtask
  task complete_block(input integer code, input integer n);
    integer loc,j,prefix;
    begin
      while(!blk_irq) begin
        if(net_tx_valid) $fatal(1,"unexpected storage request");
        tick;
      end
      loc=520+8*((releases[0]-1)%8);
      prefix=code!=0 && read_grant!=0 ? 0 : n+1;
      if(code!=0) for(j=0;j<read_grant;j=j+1)
        if(ram[1280+j]!=='hcd) $fatal(1,"error wrote data at %0d",j);
      if(ram[block_status]!==code || {ram[loc+3],ram[loc+2],ram[loc+1],ram[loc]}!==prefix ||
         ram[514]!==ram[258]) $fatal(1,"bad completion status %h length %h",ram[block_status],ram[loc]);
      for(j=0;j<n;j=j+1) begin
        if(n==20 && ram[1280+j]!==vol_serial[8*j+:8]) $fatal(1,"wrong ID byte %0d",j);
        if(n>=512 && ram[1280+j]!==wire_byte(j)) $fatal(1,"wrong read at %0d",j);
      end
      rd(0,'h200,1); rd(0,'h200,0);
    end
  endtask
  localparam LIVE=0, SHORT=1, UNSTABLE=2, CANCEL=3, DAMAGED=4, LOST=5,
             CORRUPT=6, STALE=7, TIMEOUT=8, REORDER=9;
  reg [5375:0] packet, answer, prior, original;
  task transmit(input integer op, input integer part, input bit cancelling);
    integer i, words, before_reset;
    begin
      words=op==1 ? 84 : 20; packet=0;
      while(!net_tx_valid) tick;
      repeat(3) tick;
      if(cancelling) begin
        before_reset=resets; blk_flr=1; tick; blk_flr=0;
        repeat(5) tick; rd(0,20,15);
        if(!net_fenced || resets!=before_reset) $fatal(1,"early MAC reset");
      end
      net_tx_ready=1;
      for(i=0;i<words;i=i+1) begin
        if(net_tx_valid!==1 || net_tx_keep!==255 || net_tx_last!==(i==words-1))
          $fatal(1,"TX gap or wrong length at %0d",i);
        packet[64*i+:64]=net_tx_data;
        tick;
      end
      net_tx_ready=0;
      if(packet[496+:8]!==op || packet[480+:16]!==part)
        $fatal(1,"wrong wire command %0d part %0d",packet[496+:8],packet[480+:16]);
    end
  endtask
  task exchange(input integer op, input [8*16-1:0] cut);
    begin
      if(op==1) $display("packet %0s %01344h",cut,packet);
      else $display("packet %0s %0320h",cut,packet[1279:0]);
      $fflush();
      if(!$fgets(line,32'h80000000) || $sscanf(line,"frame %h",answer)!=1)
        $fatal(1,"lost member result");
    end
  endtask
  task receive_frame(input [5375:0] response_frame, input integer n, input bit good);
    integer i;
    begin
      net_rx_valid=1; net_rx_good=0;
      for(i=0;i<n;i=i+1) begin
        net_rx_last=i==n-1; net_rx_good=net_rx_last && good;
        net_rx_data=response_frame[64*i+:64]; tick;
      end
      net_rx_valid=0; net_rx_last=0; net_rx_good=0;
      repeat(3) tick;
    end
  endtask
  task rebind;
    begin
      // The old exclusive owner is quiescent. Re-read its root, retire
      // the session on the peer and supply a new, non-reused binding.
      net_session=net_session+1;
      $display("bind %d",net_session); $fflush();
      if(!$fgets(line,32'h80000000) || $sscanf(line,"bound %h",net_minimum_generation)!=1)
        $fatal(1,"no new attachment");
      cold_reset=1; tick; cold_reset=0;
      setup(0); setup(1); setup(2); negotiate(0); ring(0,0,0);
      negotiate(1); ring(1,0,1); ring(1,1,2);
      wr(0,20,1,15); admitted[0]=1;
      if(net_fenced || net_generation!==net_minimum_generation) $fatal(1,"failed rebind");
    end
  endtask
  task volume(input integer op, input integer cut);
    integer n, part, words, start_cycle;
    reg [5375:0] first_reply;
    begin
      start_cycle=cycles; n=op==2 ? 0 : extent_words*32;
      words=op==0 ? 84 : 20;
      if(cut==CORRUPT) net_timeout=8192;
      for(part=0;part<(n==0 ? 1 : n/512);part=part+1) begin
        transmit(op,part,cut==CANCEL); original=packet;
        if(cut==SHORT) exchange(op,"short");
        else if(cut==UNSTABLE) exchange(op,"unstable");
        else exchange(op,"valid");
        first_reply=answer;
        if(cut==SHORT || cut==UNSTABLE || cut==LOST || cut==TIMEOUT) begin
          if(cut==SHORT || cut==UNSTABLE) receive_frame(answer,words,1);
          repeat(340) begin
            if(blk_irq || ram[block_status]!=='hff || offer[0]) $fatal(1,"unconfirmed operation escaped");
            tick;
          end
          transmit(op,part,0);
          if(packet!==original) $fatal(1,"retry changed request");
          if(cut==SHORT) exchange(op,"short");
          else if(cut==UNSTABLE) exchange(op,"unstable");
          else exchange(op,"valid");
          if(answer!==first_reply) $fatal(1,"repeat changed receipt");
        end
        if(cut==STALE || (cut==REORDER && part!=0)) begin
          receive_frame(prior,words,1);
          repeat(220) begin
            if(blk_irq || offer[0] || net_tx_valid || ram[block_status]!=='hff ||
               (op==0 && issued>16)) $fatal(1,"used stale sector");
            tick;
          end
        end
        if(cut==CORRUPT) begin
          receive_frame(answer,words-1,1); receive_frame(answer,words,0);
          receive_frame(answer ^ (5376'b1<<1848),words,1);
          // Authenticated candidates still need the exact binding, request
          // tag, ordinal and non-rollback generation.
          // A frame arriving while the card verifies the corrupt payload
          // must be dropped, even if its own tag would have been valid.
          receive_frame(first_reply,words,1); repeat(180) tick;
          exchange(op,"binding"); receive_frame(answer,words,1); repeat(180) tick;
          exchange(op,"wrong-tag"); receive_frame(answer,words,1); repeat(180) tick;
          exchange(op,"rollback"); receive_frame(answer,words,1); repeat(180) tick;
          exchange(op,"index"); receive_frame(answer,words,1); repeat(180) tick;
          if(blk_irq || issued!=0 || offer[0] || ram[block_status]!=='hff)
            $fatal(1,"unverified read");
          exchange(op,"valid");
        end
        if(cut!=CANCEL && cut!=TIMEOUT) receive_frame(answer,words,1);
        prior=answer;
      end
      if(cut==CANCEL) begin
        repeat(12) tick; rd(0,20,0);
        if(blk_irq || ram[block_status]!=='hff || !net_fenced) $fatal(1,"published after reset");
      end else if(cut==SHORT || cut==UNSTABLE || cut==TIMEOUT) begin
        complete_block(1,0);
        if(!net_fenced) $fatal(1,"ambiguous result not fenced");
      end else begin
        complete_block(cut==DAMAGED ? 1 : 0, (op==0 && cut!=DAMAGED) ? n : 0);
        if(net_fenced) $fatal(1,"unexpected attachment fence");
      end
      if(cut==CORRUPT) net_timeout=1024;
      if(n==1024) $display("MAC and DDR op=%0d bytes=%0d clocks=%0d",op,n,cycles-start_cycle);
    end
  endtask
  // Cut the link after the peer accepted just a prefix. A write must not
  // reach storage; a read must not change the guest, even its first byte.
  task disconnect(input bit write);
    integer j;
    begin
      extent_words=32;
      post(write,write ? 8 : 10,1024,write);
      transmit(write,0,0); exchange(write,"valid");
      if(!write) begin
        receive_frame(answer,84,1);
        transmit(0,1,0);
        if(stored!=16 || reads!=0) $fatal(1,"missing read prefix");
      end
      net_online=0; repeat(3) tick; net_online=1;
      complete_block(1,0);
      if(!net_fenced || stored!=issued || reads!=returned || stalled)
        $fatal(1,"lost link didn't fence and drain");
      if(!write) begin
        for(j=0;j<1024;j=j+1)
          if(ram[1280+j]!=='hcd) $fatal(1,"partial read on disconnect");
        issued=0; stored=0; // discard the incomplete extent after drain
      end
      rebind;
    end
  endtask
  // Split both headers. Never derive a guest reply from the request.
  localparam FS=8192, IN=FS+768, OUT=FS+2048;
  reg [63:0] node, fh;
  integer unique_id;
  task mount_files;
    begin
      file_online=1; file_session=file_session+1;
      $display("mount %d",file_session); $fflush();
      if(!$fgets(line,32'h80000000) || $sscanf(line,"mounted %h",file_minimum_generation)!=1)
        $fatal(1,"no file attachment");
    end
  endtask
  task prepare_file(input integer op, input integer n, input integer capacity);
    integer j;
    begin
      for(j=0;j<600;j=j+1) begin ram[IN+j]=0; ram[OUT+j]='hcd; end
      unique_id=releases[2]+1;
      put(FS+24,4,n-7); put(FS+56,4,capacity-5);
      put(IN,4,n); put(IN+4,4,op); put(IN+8,8,unique_id);
      put(IN+24,4,1033); put(IN+28,4,2949);
      case(op)
        26: begin put(IN+40,4,7); put(IN+44,4,41); end
        1: begin put(IN+16,8,1); put(IN+40,4,32'h656c6966); end
        14: begin put(IN+16,8,node); put(IN+40,4,2); end
        15,16,20: begin
          put(IN+16,8,node); put(IN+40,8,fh);
          if(op!=20) begin put(IN+56,4,513); put(IN+72,4,2); end
          if(op==16) for(j=0;j<513;j=j+1) ram[IN+80+j]=j*13+19;
        end
      endcase
      put(FS+258,2,unique_id);
    end
  endtask
  task file_packet(input integer op, input integer part, input bit hip, input [127:0] cut);
    integer i, n, start;
    begin
      start=cycles; n=op==1 ? 84 : 20; packet=0;
      while(!file_tx_valid) begin
        if(cycles-start>8000 || fs_irq || file_fenced) $fatal(1,"file offer %0d:%0d at %0d",op,part,cycles);
        tick;
      end
      repeat(3) tick;
      for(i=0;i<n;i=i+1) begin
        file_tx_ready=0; if(i%11==3) tick;
        file_tx_ready=1; #1;
        if(file_tx_valid!==1 || file_tx_keep!==255 || file_tx_last!==(i==n-1))
          $fatal(1,"invalid file MAC offer at %0d",i);
        packet[64*i+:64]=file_tx_data; tick;
      end
      file_tx_ready=0;
      if(packet[496+:8]!==op || packet[480+:16]!==part || (packet[160+:8]==8'h48)!==hip)
        $fatal(1,"wrong file wire command");
      if(op==1) $display("file %0s %01344h",cut,packet);
      else $display("file %0s %0320h",cut,packet[1279:0]);
      $fflush();
      if(!$fgets(line,32'h80000000) || $sscanf(line,"frame %h",answer)!=1)
        $fatal(1,"lost file result");
    end
  endtask
  task return_file(input [5375:0] response_frame, input integer n);
    integer i;
    begin
      file_rx_valid=1;
      for(i=0;i<n;i=i+1) begin
        file_rx_last=i==n-1; file_rx_data=response_frame[64*i+:64]; tick;
      end
      file_rx_valid=0; file_rx_last=0; repeat(3) tick;
    end
  endtask
  function automatic [63:0] reply_word(input integer at);
    integer j;
    for(j=0;j<8;j=j+1) reply_word[j*8+:8]=ram[OUT+at+j+(at+j<5 ? 0 : 11)];
  endfunction
  task finish_file(input integer n);
    integer j, start;
    begin
      start=cycles;
      while(releases[2]!=unique_id) begin
        if(cycles-start>4000 || fs_irq || file_fenced) $fatal(1,"file completion %0d at %0d",unique_id,cycles);
        tick;
      end
      repeat(12) tick; rd(1,'h200,ram[FS+256]==1 ? 0 : 1);
      if(reply_word(0)!==n || reply_word(8)!==unique_id)
        $fatal(1,"FUSE header got %h id %h want %d/%d",reply_word(0),reply_word(8),n,unique_id);
      for(j=5;j<16;j=j+1) if(ram[OUT+j]!=='hcd) $fatal(1,"changed grant gap");
      for(j=n+11;j<600;j=j+1) if(ram[OUT+j]!=='hcd) $fatal(1,"overwrote reply tail");
      if({ram[FS+521+8*(unique_id-1)],ram[FS+520+8*(unique_id-1)]}!==n)
        $fatal(1,"file used length");
    end
  endtask
  task file_call(input integer op, input integer n, input integer capacity);
    integer j, start;
    begin
      start=cycles;
      prepare_file(op,n,capacity); wr(1,'h104,3,1);
      for(j=0;j*512<n;j=j+1) begin
        file_packet(1,j,0,"valid");
        if(op==16 && j==1) begin
          // A lost terminal acknowledgment must not duplicate the write.
          original=packet; prior=answer; file_timeout=1024;
          file_packet(1,j,0,"valid");
          if(packet!==original || answer!==prior) $fatal(1,"unstable file retry");
          file_timeout=4096;
        end
        return_file(answer,20);
      end
      for(j=0;j*512<capacity;j=j+1) begin file_packet(0,j,0,"valid"); return_file(answer,84); end
      finish_file(capacity);
      $display("FUSE op=%0d input=%0d reply=%0d clocks=%0d",op,n,capacity,cycles-start);
    end
  endtask
  integer saved;
  initial begin
    if(!$fgets(line,32'h80000000) || $sscanf(line,"attach %h %h %h",sectors,net_minimum_generation,vol_serial)!=3)
      $fatal(1,"no attachment");
    setup(0); setup(1); setup(2); tick; cold_reset=0;
    rd(0,20,0); rd(1,20,0); rd(0,'h300,16); rd(0,'h304,0);
    rd(0,'h308,4096); rd(0,'h30c,32);
    rd(1,'h300,32'h65646974); rd(1,'h304,32'h7366); rd(1,'h324,1);
    wr(0,20,1,1); wr(0,20,1,3); wr(0,12,15,32'h10000206);
    wr(0,8,15,1); wr(0,12,15,19); wr(0,20,1,11); rd(0,20,3);
    wr(0,20,1,0); wr(0,'h100,3,0); rd(0,20,0);
    negotiate(0); ring(0,0,0); negotiate(1); ring(1,0,1); ring(1,1,2);
    wr(0,20,1,15); admitted[0]=1; wr(0,'h100,3,0);
    if(!flush_negotiated) $fatal(1,"lost flush feature");
    volume(2,LIVE);
    post(1,15,512,1); volume(1,LOST);
    post(4,0,0,0); volume(2,LIVE);
    post(0,15,512,0); volume(0,CORRUPT);
    check_local(8,0,20,0,0,20);
    if(passes!=2) $fatal(1,"missing DDR pass");
    corrupt=1; post(0,15,512,0); volume(0,DAMAGED);
    for(saved=0;saved<512;saved=saved+1)
      if(ram[1280+saved]!=='hcd) $fatal(1,"exposed damaged read");
    post(1,15,512,1); complete_block(1,0);
    if(passes!=4) $fatal(1,"missing damaged pass");
    corrupt=0;
    post(0,15,512,0); volume(0,SHORT);
    if(ram[1280]!=='hcd) $fatal(1,"short result changed payload");
    rebind; post(1,15,512,1); volume(1,UNSTABLE);
    rebind;
    check_local(0,64'hffffffffffffffff,512,0,1,0);
    check_local(1,15,511,1,1,0);
    check_local(1,15,512,0,1,0);
    check_local(7,0,0,0,2,0);
    check_local(4,1,0,0,1,0);
    hold_return=1; post(1,15,512,1);
    while(returned!=15 || reads!=16) tick;
    saved=resets; blk_flr=1; tick; blk_flr=0;
    repeat(20) tick; rd(0,20,15);
    if(resets!=saved || blk_irq || net_tx_valid || ram[block_status]!=='hff) $fatal(1,"early DDR reset");
    hold_return=0; repeat(7) tick; rd(0,20,0);
    if(resets!=saved+1 || passes!=6) $fatal(1,"lost DDR drain");
    setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15); wr(0,'h100,3,0);
    volume(2,CANCEL);
    mount_files; rebind; wr(0,'h100,3,0); volume(2,STALE);
    admitted[2:1]=3; wr(1,20,1,15);
    file_call(26,104,80); file_call(1,45,144); node=reply_word(16);
    file_call(14,48,32); fh=reply_word(16);
    file_call(16,593,24); if(reply_word(16)!==513) $fatal(1,"write count");
    file_call(15,80,529);
    for(saved=0;saved<513;saved=saved+1)
      if(ram[OUT+27+saved]!==((saved*13+19)&255)) $fatal(1,"read byte %0d",saved);
    // Withhold the ordinary FSYNC acknowledgment and a block DMA retirement.
    // The guest must still be able to return the reference from LOOKUP.
    hold_dma[0]=1; wr(0,'h100,3,0); while(!pending[0]) tick;
    saved=resets; wr(0,20,1,0); rd(0,20,15);
    prepare_file(20,56,16); wr(1,'h104,3,1); file_packet(1,0,0,"valid"); prior=answer;
    put(4096+784,8,node); put(4096+258,2,1); wr(1,'h100,3,0);
    file_packet(1,0,1,"valid"); return_file(answer,20);
    while(!fs_irq) tick;
    if(hip_ddr.passes!=1 || fs_ddr.passes!=11) $fatal(1,"missing file DDR staging");
    if(releases[1]!=1 || releases[2]!=5 || resets!=saved || blk_irq || ram[4096+520]!==0)
      $fatal(1,"hiprio or function isolation");
    rd(1,'h200,1); rd(1,'h200,0);
    hold_dma[0]=0; repeat(8) tick; rd(0,20,0); admitted[0]=0;
    if(resets!=saved+1 || flush_negotiated) $fatal(1,"bad reset completion");
    ram[FS+256]=1; return_file(prior,20);
    file_packet(0,0,0,"valid"); return_file(answer,84); finish_file(16);
    ram[FS+256]=0; file_call(38,40,16);
    // An input alias of the live hiprio table must fault before service.
    put(FS+258,2,8); put(FS,8,BASE+4096); wr(1,'h104,3,1);
    while(!fs_irq) tick;
    rd(1,'h200,2); rd(1,20,32'h1004f);
    if(releases[2]!=7 || blk_irq) $fatal(1,"cross-ring alias");
    fs_flr=1; tick; fs_flr=0; repeat(4) tick;
    rd(1,20,0); rd(1,28,0);
    if(!file_fenced) $fatal(1,"function reset reused a file session");
    $display("PASSED FUSE MAC retry and forget while ordinary and block queues stalled");
    file_online=0;
    // A guest declining FLUSH is still owed a stable completion.
    enable_flush=0; setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15);
    if(flush_negotiated) $fatal(1,"flush unexpectedly enabled");
    admitted[0]=1; check_local(4,0,0,0,2,0);
    post(1,14,512,1); volume(1,LIVE);
    if(passes!=7) $fatal(1,"unexpected DDR traffic");
    extent_words=32;
    post(1,10,1024,1); volume(1,REORDER);
    post(0,10,1024,0); volume(0,REORDER);
    disconnect(1); disconnect(0);
    extent_words=16;
    post(1,12,512,1); volume(1,TIMEOUT);
    post(0,12,512,0); complete_block(1,0);
    if(!net_fenced || ram[1280]!=='hcd) $fatal(1,"reused ambiguous attachment");
    wr(0,20,1,0); repeat(5) tick; rd(0,20,0);
    if(!net_fenced) $fatal(1,"function reset cleared fence");
    // With the file function detached, extend the block aperture. A span
    // one byte over size_max must fail even when all of it is mapped.
    admitted=0; blk_limit=BASE+8192; setup(0);
    put(16,8,BASE+2048); put(24,4,4097); put(28,4,32'h20003);
    put(32,8,BASE+1024); put(40,4,1); put(44,2,2);
    negotiate(0); ring(0,0,0); wr(0,20,1,15); admitted[0]=1; wr(0,'h100,3,0);
    while(!blk_irq) begin
      if(net_tx_valid) $fatal(1,"admitted a span larger than size_max");
      tick;
    end
    rd(0,'h200,2); rd(0,20,79);
    if(releases[0]!=0) $fatal(1,"published oversize request");
    if(passes!=11) $fatal(1,"wrong number of DDR passes: %0d",passes);
    // Retire each old session, read its root and bind a fresh owner.
    blk_flr=1; tick; blk_flr=0; repeat(8) tick; rd(0,20,0);
    net_online=0; net_session=0; blk_limit=BASE+4096; admitted=3'b110;
    for(saved=0;saved<10;saved=saved+1) begin
      mount_files; cold_reset=1; tick; cold_reset=0;
      setup(1); setup(2); negotiate(1); ring(1,0,1); ring(1,1,2);
      if(file_fenced) $fatal(1,"file recovery");
      prepare_file(26,104,80);
      if(saved==0) put(IN,4,32'h40068);
      if(saved==5) put(IN+4,4,36); // FUSE_INTERRUPT on the ordinary queue
      if(saved==8) put(FS+56,4,10); // short final grant
      file_damage=saved==2; file_hold=saved==4; expect_refusal=1;
      wr(1,20,1,15); wr(1,'h104,3,1);
      if(file_hold) begin
        while(fs_ddr.reads!=4) tick;
        fs_flr=1; tick; fs_flr=0;
        repeat(8) begin if(fs_reset_done) $fatal(1,"file reset before drain"); tick; end
        rd(1,20,32'h1000f); file_hold=0; repeat(12) tick;
      end else begin
        if(saved==9) begin
          file_timeout=1024;
          file_packet(1,0,0,"valid"); original=packet; prior=answer;
          file_packet(1,0,0,"valid");
          if(packet!==original || answer!==prior) $fatal(1,"changed file retry");
          // Drop both acknowledgments. Never fetch the saved reply.
        end
        if(saved==1 || saved==3 || saved==6 || saved==7) begin
          if(saved==7) file_packet(1,0,0,"too-large"); else file_packet(1,0,0,"valid");
          return_file(answer,20);
          if(saved!=7) begin
            if(saved==1) file_packet(0,0,0,"wrong-id");
            else if(saved==6) file_packet(0,0,0,"bad-error");
            else file_packet(0,0,0,"valid");
            if(saved==3) file_damage=1;
            return_file(answer,84);
          end
        end
        while(!fs_irq) begin
          if(file_tx_valid || (saved==8 && offer[2] && address[2]>=BASE+IN))
            $fatal(1,"serviced a rejected file request");
          tick;
        end
        rd(1,'h200,2); rd(1,20,32'h1004f);
        fs_flr=1; tick; fs_flr=0; repeat(6) tick;
      end
      if(releases[2]!=0 || ram[OUT]!=='hcd) $fatal(1,"published a rejected reply");
      if(saved==9 && !file_fenced) $fatal(1,"lost both file replies without a fence");
      rd(1,20,0); expect_refusal=0;
    end
    // A delayed terminal reply to the retired session has the same
    // operation number and length as the fresh INIT. It must not advance.
    mount_files; cold_reset=1; tick; cold_reset=0;
    setup(1); setup(2); negotiate(1); ring(1,0,1); ring(1,1,2);
    wr(1,20,1,15); prepare_file(26,104,80); wr(1,'h104,3,1);
    file_packet(1,0,0,"valid"); return_file(prior,20);
    repeat(220) begin
      if(file_tx_valid || fs_irq || file_fenced) $fatal(1,"accepted retired file acknowledgment");
      tick;
    end
    return_file(answer,20); file_packet(0,0,0,"valid"); return_file(answer,84); finish_file(80);
    file_call(1,45,144); node=reply_word(16);
    file_call(14,48,32); fh=reply_word(16);
    file_call(15,80,529);
    for(saved=0;saved<513;saved=saved+1)
      if(ram[OUT+27+saved]!==((saved*13+19)&255)) $fatal(1,"reopened byte %0d",saved);
    file_call(38,40,16);
    fs_flr=1; tick; fs_flr=0; repeat(6) tick; rd(1,20,0);
    $display("PASSED file fence, stale response and recovered read through both MAC and DDR");
    $display("PASSED split FUSE headers, unused reply bytes and short grant refusal");
    $display("PASSED file DDR staging, wrong ID, corruption and reset drain");
    $display("PASSED split block framing and used length on failed reads");
    $display("PASSED block DDR staging, corruption and reset drain");
    $display("PASSED MAC retry, stale and damaged frames, ordering and fence");
    $display("PASSED link loss after a write prefix and partial read staging");
    $display("PASSED virtio BAR, three queues, IRQ suppression, isolation and reset");
    $finish;
  end
endmodule
