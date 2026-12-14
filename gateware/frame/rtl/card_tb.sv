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
  reg pcie_clk=0, bar_reply_ready=1;
  wire pcie_reset=cold_reset;
  wire bar_ready, bar_reply_valid;
  localparam [63:0] BASE=64'h180000000;
  reg [63:0] blk_base=BASE, blk_limit=BASE+4096, fs_base=BASE+4096, fs_limit=BASE+12288;
  reg [63:0] sectors;
  reg blk_flr=0, fs_flr=0;
  wire blk_irq, fs_irq, blk_reset_done, fs_reset_done, flush_negotiated;
  wire dma_valid, dma_function, dma_write, blk_quarantine, fs_quarantine;
  wire [1:0] dma_tag;
  wire [63:0] dma_address;
  wire [15:0] dma_be;
  wire [127:0] dma_data;
  reg dma_ready=0, cpl_valid=0, cpl_failed=0, cpl_function=0;
  reg [1:0] cpl_tag=0;
  reg [127:0] cpl_data;
  wire [2:0] offer=dma_valid ? 3'b001<<dma_tag : 0;
  reg [159:0] vol_serial;
  wire [47:0] net_mac_local=48'h010000000002, net_mac_peer=48'h020000000002;
  wire [63:0] net_attachment=64'h42;
  reg mgmt_cyc=0, mgmt_stb=0, mgmt_we=0;
  reg [6:0] mgmt_adr=0;
  reg [3:0] mgmt_sel=15;
  reg [2:0] mgmt_cti=0;
  reg [1:0] mgmt_bte=0;
  reg [31:0] mgmt_dat_w=0;
  wire [31:0] mgmt_dat_r;
  wire mgmt_ack, mgmt_err;
  reg [63:0] net_session=1, net_minimum_generation;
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
  // Keep the directed fault edges aligned. The Linux and standalone
  // bridge tests exercise independent clock edges and rates.
  wire net_tx_reset=cold_reset, net_rx_reset=cold_reset;
  wire file_tx_reset=cold_reset, file_rx_reset=cold_reset;
  wire net_rx_drop, file_rx_drop;
  tidefs_virtio_card dut(.net_tx_clk(clk), .net_rx_clk(clk), .file_tx_clk(clk),
                         .file_rx_clk(clk), .*);

  reg [7:0] ram[0:12287];
  reg [2:0] pending=0, admitted=0, hold_dma=0, drain=0;
  reg [127:0] response[0:2];
  integer posted[0:2], releases[0:2];
  reg cross_page=0;
  reg [127:0] value[0:2][0:1];
  reg [15:0] lanes[0:2][0:1];
  integer offset[0:2][0:1];
  integer resets=0, file_resets=0, cycles=0, stalls=0, drains=0;
  reg dma_stalled=0, stop_dma=0, fail_next=0, wrong_function=0;
  wire [211:0] command={dma_function,dma_tag,dma_write,dma_address,dma_be,dma_data};
  reg [211:0] held_command;

  // Model posted writes, not write acknowledgments. Delay all stores
  // until the associated ordering read completes. Return at most one
  // result per clock, even with multiple independent live tags.
  task return_dma;
    integer q,j,k,a;
    begin
      cpl_valid=0; cpl_data='x;
      for(q=2;q>=0;q=q-1) begin
        if(cold_reset) begin pending[q]=0; posted[q]=0; end
        if(!cpl_valid && pending[q] && !hold_dma[q]) begin
          cpl_valid=1; cpl_tag=q; cpl_function=(q!=0)^wrong_function;
          cpl_failed=fail_next; cpl_data=response[q];
          if(drain[q] && !cpl_failed) begin
            for(k=0;k<posted[q];k=k+1) begin
              a=offset[q][k];
              for(j=0;j<16;j=j+1) if(lanes[q][k][j]) ram[a+j]=value[q][k][8*j+:8];
              if(a%4096==512 && lanes[q][k][2]) begin
                if(lanes[q][k]!==16'h000c) $fatal(1,"split release index");
                releases[q]=releases[q]+1;
              end
            end
            posted[q]=0; drains=drains+1;
          end
        end
      end
    end
  endtask
  task accept_dma;
    integer q,j,k,a;
    begin
      if(dma_stalled && (!dma_valid || command!==held_command)) $fatal(1,"lost DMA offer");
      dma_stalled=dma_valid && !dma_ready;
      if(dma_stalled) begin stalls=stalls+1; held_command=command; end
      if(dma_valid && dma_ready) begin
        q=dma_tag; a=dma_address-BASE;
        if(q>2 || dma_function!==(q!=0) || pending[q] || !admitted[q] ||
           dma_address<BASE+4096*q || dma_address>=(cross_page ? blk_limit : BASE+4096*(q+1)) ||
           (dma_be ? dma_address[3:0]!=0 : dma_address[1:0]!=0))
          $fatal(1,"unowned DMA tag %0d addr %h",q,dma_address);
        if(dma_write) begin
          k=posted[q];
          if(k==2 || !dma_be || (k==1 && a!=offset[q][0]+16)) $fatal(1,"bad posted write");
          if(expect_refusal && q==2) $fatal(1,"file fault leaked guest bytes");
          offset[q][k]=a; lanes[q][k]=dma_be; value[q][k]=dma_data; posted[q]=k+1;
          for(j=0;j<16;j=j+1) if(!dma_be[j] && dma_data[8*j+:8]!==0)
            $fatal(1,"data outside byte mask");
        end else begin
          if((!dma_be)!=(posted[q]!=0) || (!dma_be && a!=(cross_page ? 260 : 4096*q+256)))
            $fatal(1,"missing DMA drain");
          drain[q]=!dma_be; response[q]='x; pending[q]=1;
          for(j=0;j<16;j=j+1) if(dma_be[j]) response[q][8*j+:8]=ram[a+j];
        end
      end
      if(cpl_valid) pending[cpl_tag]=0;
    end
  endtask
  task tick;
    integer j;
    begin
      cycles=cycles+1;
      if(cycles>220000) $fatal(1,"card timeout DDR %0d/%0d %0d/%0d",stored,issued,returned,reads);
      ddr_cmd_ready=cycles%5!=1;
      ddr_wdata_ready=stored<issued && cycles%4!=3;
      ddr_rdata_valid=returned<reads && cycles%3!=2 && !(hold_return && returned==extent_words-1);
      ddr_rdata_data=ddr_rdata_valid ? memory[returned] : 'x;
      if(corrupt && returned==extent_words-1) ddr_rdata_data[255]=~ddr_rdata_data[255];
      dma_ready=!stop_dma && cycles%5!=2;
      return_dma;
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
        if(pending[0] || posted[0] || net_tx_valid) $fatal(1,"reset acknowledged before drain");
        resets=resets+1;
      end
      if(fs_reset_done) begin
        if(pending[2:1] || posted[1] || posted[2]) $fatal(1,"file DMA released");
        file_resets=file_resets+1;
      end
      if((blk_flr && blk_irq) || (fs_flr && fs_irq)) $fatal(1,"interrupt during FLR");
      accept_dma;
      if(file_stalled && (!file_tx_valid || {file_tx_last,file_tx_data}!==file_held))
        $fatal(1,"changed stalled file frame");
      file_stalled=file_tx_valid && !file_tx_ready;
      file_held={file_tx_last,file_tx_data};
      if(tx_stalled && (!net_tx_valid || {net_tx_last,net_tx_data}!==tx_held))
        $fatal(1,"changed stalled TX");
      tx_stalled=net_tx_valid && !net_tx_ready;
      tx_held={net_tx_last,net_tx_data};
      clk=1; pcie_clk=1;
      #1; clk=0; pcie_clk=0; cpl_valid=0; #1;
    end
  endtask
  task submit_bar(input bit f, input [11:0] a);
    integer start;
    begin
      start=cycles;
      bar_function=f; bar_address=a; bar_valid=1; #1;
      while(!bar_ready) begin
        if(cycles-start>128) $fatal(1,"stuck BAR function %0d addr %h",f,a);
        tick;
      end
      tick; bar_valid=0; bar_write=0; bar_data='x; bar_address='x; bar_function='x;
      while(!bar_reply_valid) begin
        if(cycles-start>160) $fatal(1,"missing BAR reply");
        tick;
      end
    end
  endtask
  task wr(input bit f, input [11:0] a, input [3:0] be, input [31:0] d);
    begin
      bar_enable=be; bar_data=d; bar_write=1; submit_bar(f,a); tick;
    end
  endtask
  task rd(input bit f, input [11:0] a, input [31:0] expected);
    begin
      bar_enable=15; submit_bar(f,a);
      if(bar_result!==expected) $fatal(1,"function %0d BAR %h: got %h want %h",f,a,bar_result,expected);
      tick;
    end
  endtask
  task check_blocked(input bit f);
    begin
      bar_function=f; #1;
      if(bar_ready!==0) $fatal(1,"accepted BAR during FLR");
    end
  endtask
  reg enable_flush=1;
  task negotiate(input bit f);
    begin
      wr(f,20,1,1); wr(f,20,1,3); rd(f,16,f?32'h2ffff:32'h1ffff);
      rd(f,4,f?0:32'h6206); wr(f,0,15,1); rd(f,4,19);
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
        if(cross_page && i==1) ptr=ptr+2;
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
        repeat(5) tick; check_blocked(0);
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
  // The trusted manager holds the bus for a wait edge and a response
  // edge. Sample before the latter: a successful write changes the map.
  reg [31:0] sampled;
  task manage(input bit write, input [6:0] address, input [31:0] value, input bit ok);
    begin
      mgmt_cyc=1; mgmt_stb=1; mgmt_we=write; mgmt_adr=address; mgmt_dat_w=value; #1;
      if({mgmt_ack,mgmt_err,mgmt_dat_r}!==0) $fatal(1,"early management reply");
      tick;
      if(mgmt_ack!==ok || mgmt_err!==!ok || ((!ok || write) && mgmt_dat_r!==0))
        $fatal(1,"management word %d write %b: ACK %b ERR %b",address,write,mgmt_ack,mgmt_err);
      sampled=mgmt_dat_r; tick;
      mgmt_cyc=0; mgmt_stb=0; mgmt_dat_w=0; #1;
      if({mgmt_ack,mgmt_err,mgmt_dat_r}!==0) $fatal(1,"late management reply");
    end
  endtask
  task check_bound(input bit files, input bit expected);
    begin
      manage(0,31,0,1);
      if(!sampled[0] || sampled[files+1]!==expected) $fatal(1,"attachment status %h",sampled);
    end
  endtask
  reg [63:0] seen;
  task generation(input bit files);
    begin
      // Called only while offline.
      manage(0,files ? 62 : 46,0,1); seen[31:0]=sampled;
      manage(0,files ? 63 : 47,0,1); seen[63:32]=sampled;
    end
  endtask
  task stage_identity(input bit files, input [63:0] floor);
    reg [383:0] payload;
    integer i;
    begin
      payload={{32{files ? 8'h64 : 8'h73}},floor,files ? file_session : net_session};
      for(i=0;i<12;i=i+1) manage(1,(files ? 48 : 32)+i,payload[32*i+:32],1);
    end
  endtask
  task stage_grant(input bit files, input [63:0] floor);
    begin
      stage_identity(files,floor);
      if(!files) begin manage(1,44,sectors[31:0],1); manage(1,45,sectors[63:32],1); end
    end
  endtask
  task install(input bit files);
    reg [63:0] floor;
    begin
      floor=files ? file_minimum_generation : net_minimum_generation;
      stage_grant(files,floor); manage(1,files ? 60 : 46,1,1);
      check_bound(files,1); generation(files);
      if(seen!==floor || (files ? file_fenced : net_fenced)) $fatal(1,"failed attachment");
      if(files) file_online=1; else net_online=1;
    end
  endtask
  // "data-lab9", with a one-byte final word and six words of padding.
  localparam [287:0] MOUNT_TAG = 72'h3962616c2d61746164;
  task check_name(input [287:0] expected);
    integer i;
    begin
      for(i=0;i<9;i=i+1) rd(1,'h300+4*i,expected[32*i+:32]);
      rd(1,'h324,1);
    end
  endtask
  task write_resources(input [31:0] region);
    reg [959:0] config_words;
    integer i;
    begin
      config_words={32'd4096,file_attachment,16'd0,file_mac_peer,16'd0,file_mac_local,
                    32'd4096,net_attachment,16'd0,net_mac_peer,16'd0,net_mac_local,
                    fs_limit,fs_base,blk_limit,blk_base,vol_serial,sectors,region};
      for(i=0;i<30;i=i+1) manage(1,i,config_words[32*i+:32],1);
    end
  endtask
  task write_name(input [287:0] name);
    integer i;
    begin
      for(i=0;i<9;i=i+1) manage(1,64+i,name[32*i+:32],1);
    end
  endtask
  task write_map(input [31:0] region);
    begin
      write_resources(region); write_name(MOUNT_TAG);
    end
  endtask
  task cold_start;
    begin
      net_online=0; file_online=0; cold_reset=1; tick; cold_reset=0;
      manage(0,31,0,1); if(sampled!==0) $fatal(1,"attached on cold reset");
      write_map(ddr_region); manage(1,30,1,1);
      install(0);
    end
  endtask
  // A grant can span both halves of the visible count. Try a high word
  // on a cold test map before the file-backed replay supplies live I/O.
  task capacity_changes;
    reg [63:0] initial_size, prior;
    begin
      initial_size=sectors; prior=net_minimum_generation;
      sectors=initial_size+8;
      stage_grant(0,prior); manage(1,46,1,0); // first must match boot map
      sectors=initial_size; install(0);
      net_online=0; manage(1,47,1,1);
      net_session=net_session+1;
      stage_identity(0,prior+1); manage(1,44,24,1); manage(1,46,1,0); // missing high half
      manage(1,45,1,0); manage(1,46,1,0); // no leftover low half
      sectors=initial_size-8; stage_grant(0,prior+1); manage(1,46,1,0);
      sectors=initial_size+1; stage_grant(0,prior+1); manage(1,46,1,0);
      sectors=64'h0040000000000000; stage_grant(0,prior+1); manage(1,46,1,0);
      sectors=64'h0000000100000018;
      stage_grant(0,prior); manage(1,46,1,0); // growth without publication
      stage_grant(0,prior+1); rd(0,'h300,initial_size); rd(0,'h304,0);
      manage(1,46,1,1); rd(0,'h300,24); rd(0,'h304,1);
      manage(1,47,1,1);
      sectors=initial_size; net_session=net_session+1;
      stage_grant(0,prior+2); manage(1,46,1,0); // shrink to original
      rd(0,'h300,24); rd(0,'h304,1); check_bound(0,0);
      net_session=1;
      $display("PASSED atomic offline capacity growth, shrink and partial grant refusal");
    end
  endtask
  task management_faults;
    integer i;
    begin
      net_online=0; tick; cold_reset=0;
      manage(1,30,1,0); manage(1,32,1,0); // no owner before lock
      mgmt_cyc=1; mgmt_stb=1; mgmt_we=1; mgmt_adr=0; tick;
      mgmt_cyc=0; tick; mgmt_stb=0; manage(1,1,0,0); // abandoned first word
      mgmt_sel=7; manage(1,0,0,0); mgmt_sel=15;
      mgmt_cti=2; manage(1,0,0,0); mgmt_cti=0;
      write_resources(ddr_region); manage(1,30,1,0); // absent tag
      write_resources(ddr_region); manage(1,64,65,1); manage(1,66,0,0);
      write_resources(ddr_region); write_name(0); manage(1,30,1,0);
      write_resources(ddr_region); write_name(40'h4100434241); manage(1,30,1,0);
      write_resources(ddr_region); write_name(16'h2041); manage(1,30,1,0);
      write_resources(ddr_region); write_name({8'hff,{35{8'h41}}}); manage(1,30,1,0);
      check_name(0);
      write_map(512); manage(1,30,1,0); // truncation would select region zero
      blk_limit=blk_base; write_map(ddr_region); manage(1,30,1,0);
      blk_limit=BASE+4096; rd(0,'h300,0); wr(0,20,1,1); rd(0,20,0);
      write_resources(ddr_region); write_name(65); check_name(0);
      manage(1,30,1,1); check_name(65);
      manage(1,64,66,0); manage(1,96,0,0); manage(0,127,0,0);
      wr(1,'h300,15,66); check_name(65);
      $display("PASSED mount tag lock, padding, BAR isolation and high address rejection");
      manage(1,32,1,1); manage(1,49,0,0); manage(1,33,0,0);
      stage_grant(0,net_minimum_generation); manage(1,31,0,1); manage(1,46,1,0);
      stage_grant(0,net_minimum_generation); manage(1,60,1,0); manage(1,46,1,0);
      for(i=0;i<8;i=i+1) begin
        stage_grant(0,net_minimum_generation);
        manage(0,36+i,0,0); manage(1,46,1,0);
        stage_grant(1,1); manage(0,52+i,0,0); manage(1,60,1,0);
        rd(0,(36+i)*4,0); rd(1,(52+i)*4,0);
      end
      check_bound(0,0); check_bound(1,0);
      // A cold reset must also invalidate a complete but uncommitted grant.
      stage_grant(0,net_minimum_generation); cold_reset=1; tick; cold_reset=0;
      write_map(ddr_region); manage(1,30,1,1); manage(1,46,1,0);
      check_bound(0,0);
      capacity_changes;
      $display("PASSED Wishbone load, lock, owner isolation, key read refusal and abort");
    end
  endtask
  task rebind;
    reg [63:0] previous;
    begin
      wr(0,20,1,0); rd(0,20,0); admitted[0]=0;
      manage(1,47,1,0); check_bound(0,1); // still online
      net_online=0; manage(1,47,1,1); check_bound(0,0);
      wr(0,20,1,1); rd(0,20,0); // no guest admission while detached
      generation(0); previous=seen;
      stage_grant(0,previous); manage(1,46,1,0); // same session
      net_session=net_session+1;
      stage_grant(0,previous-1); manage(1,46,1,0);
      check_bound(0,0); generation(0);
      if(seen!==previous) $fatal(1,"block rollback");
      stage_grant(0,previous); manage(1,46,3,0); check_bound(0,0);
      $display("bind %d",net_session); $fflush();
      if(!$fgets(line,32'h80000000) || $sscanf(line,"bound %h",net_minimum_generation)!=1)
        $fatal(1,"no new attachment");
      install(0);
      setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15); admitted[0]=1;
    end
  endtask
  task volume(input integer op, input integer cut);
    integer n, part, words, start_cycle;
    reg [5375:0] first_reply;
    begin
      start_cycle=cycles; n=op==2 ? 0 : extent_words*32;
      words=op==0 ? 84 : 20;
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
      file_online=0;
      if(file_session!=0) begin
        manage(1,61,1,1); check_bound(1,0);
        stage_grant(1,file_minimum_generation); manage(1,60,1,0);
      end
      file_session=file_session+1;
      generation(1);
      if(seen>1) begin
        stage_grant(1,seen-1); manage(1,60,1,0); check_bound(1,0);
      end
      $display("mount %d",file_session); $fflush();
      if(!$fgets(line,32'h80000000) || $sscanf(line,"mounted %h",file_minimum_generation)!=1)
        $fatal(1,"no file attachment");
      install(1); check_name(MOUNT_TAG);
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
  task finish_file_reply(input integer n, input integer error_code);
    integer j, start;
    begin
      start=cycles;
      while(releases[2]!=unique_id) begin
        if(cycles-start>(error_code ? 8000 : 4000) || fs_irq ||
           (error_code ? file_tx_valid : file_fenced))
          $fatal(1,"file completion %0d at %0d",unique_id,cycles);
        tick;
      end
      repeat(24) tick; rd(1,'h200,ram[FS+256]==1 ? 0 : 1);
      if(reply_word(0)!=={error_code,n} || reply_word(8)!==unique_id)
        $fatal(1,"FUSE header got %h id %h want %d/%d/%d",reply_word(0),reply_word(8),n,error_code,unique_id);
      for(j=5;j<16;j=j+1) if(ram[OUT+j]!=='hcd) $fatal(1,"changed grant gap");
      for(j=n+11;j<600;j=j+1) if(ram[OUT+j]!=='hcd) $fatal(1,"overwrote reply tail");
      if({ram[FS+521+8*(unique_id-1)],ram[FS+520+8*(unique_id-1)]}!==n)
        $fatal(1,"file used length");
    end
  endtask
  task finish_file(input integer n);
    finish_file_reply(n,0);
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
          original=packet; prior=answer;
          file_packet(1,j,0,"valid");
          if(packet!==original || answer!==prior) $fatal(1,"unstable file retry");
        end
        return_file(answer,20);
      end
      for(j=0;j*512<capacity;j=j+1) begin file_packet(0,j,0,"valid"); return_file(answer,84); end
      finish_file(capacity);
      $display("FUSE op=%0d input=%0d reply=%0d clocks=%0d",op,n,capacity,cycles-start);
    end
  endtask
  // These cases use only queue-local commands. No storage peer is active.
  task pcie_clocks;
    integer b,f;
    begin
      cold_start; admitted=1;
      // An accepted BAR must survive a stopped system clock. Change the
      // input bus at once. Then run sys with the PCIe clock stopped.
      bar_valid=1; bar_function=1; bar_address='h300; bar_enable=15; bar_reply_ready=0; #1;
      if(!bar_ready) $fatal(1,"BAR not ready");
      pcie_clk=1; #1; pcie_clk=0; #1;
      bar_valid=0; bar_function=0; bar_address='h100;
      repeat(16) begin
        pcie_clk=1; #1; pcie_clk=0; #1;
        if(bar_ready || bar_reply_valid) $fatal(1,"BAR retired without sys");
      end
      repeat(16) begin
        clk=1; #1; clk=0; #1;
        if(bar_ready || bar_reply_valid) $fatal(1,"BAR returned without PCIe");
      end
      // Hold both FLRs through acknowledgment. Only the file FLR depends
      // on this reply. Neither a stalled reply nor a held FLR may repeat.
      b=resets; f=file_resets; fs_flr=1; blk_flr=1;
      repeat(6) tick;
      repeat(16) begin
        if(bar_reply_valid!==1 || bar_result!==MOUNT_TAG[31:0] || fs_reset_done || bar_ready)
          $fatal(1,"lost earlier file BAR");
        tick;
      end
      if(resets!=b+1 || file_resets!=f) $fatal(1,"FLR waited on wrong BAR");
      bar_reply_ready=1; tick; repeat(20) tick;
      if(bar_reply_valid || resets!=b+1 || file_resets!=f+1) $fatal(1,"FLR count");
      check_blocked(0); check_blocked(1); blk_flr=0; fs_flr=0; tick;
      rd(1,20,0); rd(0,20,0);

      // Two local I/O errors. Keep the first read-to-clear response stalled
      // past the next publication. It must not clear the second interrupt.
      setup(0); put(768,4,8); put(258,2,2); negotiate(0); ring(0,0,0);
      wr(0,20,1,15); wr(0,'h100,3,0);
      while(!blk_irq) tick;
      bar_reply_ready=0; bar_enable=1; submit_bar(0,'h200);
      if(releases[0]!=1) $fatal(1,"expected first IRQ");
      repeat(6) tick;
      if(blk_irq) $fatal(1,"ISR not cleared");
      while(!blk_irq) begin
        if(bar_ready || bar_reply_valid!==1 || bar_result!==1) $fatal(1,"lost ISR result");
        tick;
      end
      if(releases[0]!=2 || bar_result!==1) $fatal(1,"expected second IRQ");
      bar_reply_ready=1; tick; rd(0,'h200,1); rd(0,'h200,0);
      $display("PASSED PCIe stopped clocks, held BAR reply, independent FLR and read-to-clear");
    end
  endtask
  task page_boundary;
    integer j,start;
    begin
      // Give block all three pages. Cross the first boundary with a
      // readable header and the second with the writable serial number.
      blk_limit=BASE+12288; cold_start; admitted=1; cross_page=1; setup(0);
      put(0,8,BASE+4093); put(4093,16,8);
      put(16,8,BASE+8185); put(24,4,21);
      for(j=8184;j<=8206;j=j+1) ram[j]='hcd;
      // A 2-byte-aligned avail ring at +258 needs the dword at +260
      // for ordering reads. The preceding dword would start outside it.
      put(258,4,32'h10000); negotiate(0); ring(0,0,0);
      start=drains; wr(0,20,1,15); wr(0,'h100,3,0);
      while(!blk_irq) tick;
      rd(0,'h200,1);
      if(drains!=start+5 || releases[0]!=1 || ram[520]!==21 || ram[8205]!==0 ||
         ram[8184]!=='hcd || ram[8206]!=='hcd) $fatal(1,"cross-page release");
      for(j=0;j<20;j=j+1) if(ram[8185+j]!==vol_serial[8*j+:8]) $fatal(1,"cross-page ID");
      blk_flr=1; tick; blk_flr=0; repeat(6) tick; rd(0,20,0);
      cross_page=0;
      // The block aperture still covers all three pages. A span
      // one byte over size_max must fail even when all of it is mapped.
      admitted=0; setup(0);
      put(16,8,BASE+2048); put(24,4,4097); put(28,4,32'h20003);
      put(32,8,BASE+1024); put(40,4,1); put(44,2,2);
      negotiate(0); ring(0,0,0); wr(0,20,1,15); admitted[0]=1; wr(0,'h100,3,0);
      while(!blk_irq) begin
        if(net_tx_valid) $fatal(1,"admitted a span larger than size_max");
        tick;
      end
      rd(0,'h200,2); rd(0,20,79);
      if(releases[0]!=0) $fatal(1,"published oversize request");
      blk_limit=BASE+4096;
    end
  endtask
  task dma_faults;
    integer before_reset;
    begin
      cold_start; admitted=1;
      setup(0); negotiate(0); ring(0,0,0);
      // A split header: fail the second read. The first byte cannot be
      // delivered alone or authorize any guest write.
      put(0,8,BASE+767); put(767,16,8);
      wr(0,20,1,15); wr(0,'h100,3,0);
      while(!(offer[0] && dma_address==BASE+768)) tick;
      while(!pending[0]) tick;
      fail_next=1; tick; fail_next=0;
      while(!blk_irq) tick;
      rd(0,'h200,2); rd(0,20,79);
      if(releases[0] || posted[0] || blk_quarantine) $fatal(1,"failed read escaped");
      blk_flr=1; tick; blk_flr=0; repeat(6) tick; rd(0,20,0);

      // Stall the first posted write across FLR, then withhold its drain.
      setup(0); put(768,4,8); negotiate(0); ring(0,0,0);
      wr(0,20,1,15); wr(0,'h100,3,0);
      while(!(dma_valid && dma_write)) tick;
      stop_dma=1; before_reset=resets; blk_flr=1; tick; blk_flr=0;
      repeat(21) tick; stop_dma=0; hold_dma[0]=1;
      while(!pending[0]) tick;
      repeat(21) tick;
      if(posted[0]!=1 || resets!=before_reset || ram[1024]!==8'hff || blk_irq)
        $fatal(1,"released before drain");
      // Deliver the ordering read while sys is stopped. Neither the
      // return nor the later FLR acknowledgment may be a transient pulse.
      hold_dma[0]=0; return_dma; #1;
      if(!cpl_valid || dma_valid) $fatal(1,"no isolated ordering return");
      accept_dma; pcie_clk=1; #1; pcie_clk=0; cpl_valid=0; #1;
      repeat(16) begin
        pcie_clk=1; #1; pcie_clk=0; #1;
        if(blk_reset_done || dma_valid || blk_irq) $fatal(1,"reset without sys drain");
      end
      repeat(16) begin
        clk=1; #1; clk=0; #1;
        if(blk_reset_done || dma_valid || blk_irq) $fatal(1,"reset without PCIe edge");
      end
      repeat(6) tick; rd(0,20,0);
      if(resets!=before_reset+1 || ram[1024]!==8'd1 || releases[0]) $fatal(1,"late store");

      // A failed ordering read cannot establish that the store retired.
      setup(0); put(768,4,8); negotiate(0); ring(0,0,0);
      wr(0,20,1,15); wr(0,'h100,3,0);
      while(!(pending[0] && drain[0])) tick;
      fail_next=1; tick; fail_next=0;
      while(!blk_irq) tick;
      rd(0,'h200,2); before_reset=resets;
      blk_flr=1; tick; blk_flr=0; repeat(20) tick;
      net_online=0; manage(1,47,1,0); check_bound(0,1);
      if(!blk_quarantine || fs_quarantine || resets!=before_reset || releases[0])
        $fatal(1,"failed drain released");
      // Only destructive isolation can recover. A wrong-function return
      // makes the shared endpoint suspect, not just the requesting queue.
      cold_start;
      setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15);
      while(!pending[0]) tick;
      wrong_function=1; tick; wrong_function=0;
      if(!blk_quarantine || !fs_quarantine) $fatal(1,"misrouted completion");
      blk_flr=1; fs_flr=1; tick; blk_flr=0; fs_flr=0; repeat(6) tick;
      net_online=0; repeat(12) tick; manage(1,47,1,0); check_bound(0,1);
      if(!blk_quarantine || !fs_quarantine || blk_reset_done || fs_reset_done || !stalls || !drains)
        $fatal(1,"quarantine cleared");
      $display("PASSED shared DMA stalls, split read failure, posted writes and quarantine");
    end
  endtask
  integer saved;
  initial begin
    // Keep clocks stopped and all resets asserted through the 100 ns
    // UNISIM global reset. Then exercise the same cold start as RTL.
    #110;
    if(!$fgets(line,32'h80000000) || $sscanf(line,"attach %h %h %h",sectors,net_minimum_generation,vol_serial)!=3)
      $fatal(1,"no attachment");
    management_faults;
    setup(0); setup(1); setup(2); cold_start;
    rd(0,20,0); rd(1,20,0); rd(0,'h300,16); rd(0,'h304,0);
    rd(0,'h308,4096); rd(0,'h30c,32);
    check_name(MOUNT_TAG);
    wr(0,20,1,1); wr(0,20,1,3); wr(0,12,15,32'h10000206);
    wr(0,8,15,1); wr(0,12,15,19); wr(0,20,1,11); rd(0,20,3);
    wr(0,20,1,0); wr(0,'h100,3,0); rd(0,20,0);
    negotiate(0); ring(0,0,0);
    wr(0,20,1,15); admitted[0]=1; wr(0,'h100,3,0);
    if(!flush_negotiated) $fatal(1,"lost flush feature");
    // The block operation is live. A second manager transaction must
    // neither displace its DMA bounds nor move any DDR reservation.
    manage(1,0,0,0); manage(1,8,0,0); manage(1,30,1,0);
    net_session=net_session+1; sectors=sectors+8;
    stage_grant(0,net_minimum_generation+1); manage(1,46,1,0); check_bound(0,1);
    net_session=net_session-1; sectors=sectors-8;
    rd(0,'h300,16); rd(0,'h304,0);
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
    repeat(20) tick; check_blocked(0);
    if(resets!=saved || blk_irq || net_tx_valid || ram[block_status]!=='hff) $fatal(1,"early DDR reset");
    hold_return=0; repeat(7) tick; rd(0,20,0);
    if(resets!=saved+1 || passes!=6) $fatal(1,"lost DDR drain");
    setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15); wr(0,'h100,3,0);
    volume(2,CANCEL);
    mount_files; negotiate(1); ring(1,0,1); ring(1,1,2);
    rebind; wr(0,'h100,3,0); volume(2,STALE);
    admitted[2:1]=3; wr(1,20,1,15);
    file_call(26,104,80); file_call(1,45,144); node=reply_word(16);
    file_call(14,48,32); fh=reply_word(16);
    file_call(16,593,24); if(reply_word(16)!==513) $fatal(1,"write count");
    file_call(15,80,529);
    for(saved=0;saved<513;saved=saved+1)
      if(ram[OUT+27+saved]!==((saved*13+19)&255)) $fatal(1,"read byte %0d",saved);
    // Virtio status reset is observable by polling, not an FLR acknowledgment.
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
    if(resets!=saved || flush_negotiated) $fatal(1,"bad reset completion");
    // The pending ordinary file sync still owns its operation and tag.
    // Replace block without replaying or cancelling that sync.
    rebind; rd(1,20,32'h1000f);
    check_bound(1,1);
    if(file_fenced || file_tx_valid || releases[2]!=5) $fatal(1,"lost FSYNC");
    wr(0,20,1,0); rd(0,20,0); admitted[0]=0;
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
    if(passes!=11) $fatal(1,"wrong number of DDR passes: %0d",passes);
    // Retire each old session, read its root and bind a fresh owner.
    blk_flr=1; tick; blk_flr=0; repeat(8) tick; rd(0,20,0);
    // Withhold one DMA return across file retirement. Only the file
    // queues may lose ownership. The original block request must finish.
    setup(0); put(768,4,8); negotiate(0); ring(0,0,0);
    admitted=7; hold_dma[0]=1; wr(0,20,1,15); wr(0,'h100,3,0);
    while(!pending[0]) tick;
    for(saved=0;saved<10;saved=saved+1) begin
      mount_files;
      setup(1); setup(2); negotiate(1); ring(1,0,1); ring(1,1,2);
      if(saved==0) begin
        check_bound(0,1);
        if(!pending[0] || !net_fenced) $fatal(1,"file handoff lost block debt");
        hold_dma[0]=0; while(!blk_irq) tick;
        rd(0,'h200,1); rd(0,20,15);
        if(releases[0]!=1 || ram[1024]!==1) $fatal(1,"lost block command during file recovery");
      end
      prepare_file(26,104,80);
      if(saved==0) put(IN,4,32'h40068);
      if(saved==5) put(IN+4,4,36); // FUSE_INTERRUPT on the ordinary queue
      if(saved==8) put(FS+56,4,10); // short final grant
      file_damage=saved==2; file_hold=saved==4; expect_refusal=saved!=7 && saved!=9;
      wr(1,20,1,15); wr(1,'h104,3,1);
      if(file_hold) begin
        while(fs_ddr.reads!=4) tick;
        fs_flr=1; tick; fs_flr=0;
        repeat(8) begin if(fs_reset_done) $fatal(1,"file reset before drain"); tick; end
        check_blocked(1); file_online=0; manage(1,61,1,0); check_bound(1,1);
        file_hold=0; repeat(12) tick;
      end else begin
        if(saved==9) begin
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
        if(saved==7 || saved==9) begin
          finish_file_reply(16,-5);
          rd(1,20,32'h1000f);
          if(!file_fenced) $fatal(1,"failed exchange did not fence the attachment");
        end else begin
          while(!fs_irq) begin
            if(file_tx_valid || (saved==8 && offer[2] && dma_address>=BASE+IN))
              $fatal(1,"serviced a rejected file request");
            tick;
          end
          rd(1,'h200,2); rd(1,20,32'h1004f);
        end
        fs_flr=1; tick; fs_flr=0; repeat(6) tick;
      end
      if(expect_refusal && (releases[2]!=0 || ram[OUT]!=='hcd)) $fatal(1,"published a rejected reply");
      rd(1,20,0); expect_refusal=0;
    end
    // A delayed terminal reply to the retired session has the same
    // operation number and length as the fresh INIT. It must not advance.
    mount_files;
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
    $display("PASSED independent attachment replacement during block DMA and file sync");
    pcie_clocks; page_boundary; dma_faults;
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
