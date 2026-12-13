// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Decoded endpoint, host memory, a live volume and scripted filesystem replies.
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
  wire [2:0] offer, writing, flush, request, last, reply_ready;
  wire [63:0] address[0:2];
  wire [4:0] size[0:2], bytes[0:2];
  wire [127:0] data[0:2], payload[0:2];
  reg [2:0] ack=0, idle=7, reply=0, hold_dma=0, hold_service=0;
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
  wire [4:0] grant_size[1:2];
  wire [2:1] grant_ready;
  reg [127:0] file_reply=0;
  localparam [127:0] DESTROY_REPLY={64'd1,32'd0,32'd16};
  reg file_hold=0, file_damage=0, wrong_id=0, bad_error=0;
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
`define PORT(p,i) `DMA(p,i), \
  .p``_service_idle(idle[i]), .p``_service_flush(flush[i]), \
  .p``_request_valid(request[i]), .p``_request_ready(!hold_service[i]), \
  .p``_request_last(last[i]), .p``_request_size(bytes[i]), .p``_request_data(payload[i]), \
  .p``_reply_valid(reply[i]), .p``_reply_ready(reply_ready[i]), \
  .p``_reply_length(i==1 ? 18'd0 : 18'd16), .p``_reply_status(8'd0), \
  .p``_capacity(), .p``_input_bytes(), .p``_output_ready(grant_ready[i]), \
  .p``_output_size(grant_size[i]), .p``_output_valid(i==2), .p``_output_data(file_reply)
  tidefs_virtio_card dut(`DMA(blk,0), `PORT(hip,1), `PORT(fs,2), .*);
`undef PORT
`undef DMA

  reg [7:0] ram[0:12287];
  reg [2:0] pending=0, store, admitted=0;
  reg [127:0] value[0:2];
  integer offset[0:2], count[0:2], received[0:2], releases[0:2];
  integer resets=0, cycles=0;
  task tick;
    integer q,j,a;
    begin
      cycles=cycles+1;
      if(cycles>60000) $fatal(1,"card timeout DDR %0d/%0d %0d/%0d",stored,issued,returned,reads);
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
        if(q!=0 && request[q] && !hold_service[q]) begin
          if(flush[q]) $fatal(1,"request during reset");
          for(j=0;j<bytes[q];j=j+1)
            if(payload[q][8*j+:8]!==ram[4096*q+768+received[q]+j]) $fatal(1,"service data");
          received[q]=received[q]+bytes[q];
          if(last[q] && received[q]!=(q==1?48:40)) $fatal(1,"service length");
        end
      end
      if(tx_stalled && (!net_tx_valid || {net_tx_last,net_tx_data}!==tx_held))
        $fatal(1,"changed stalled TX");
      tx_stalled=net_tx_valid && !net_tx_ready;
      tx_held={net_tx_last,net_tx_data};
      pending=cold_reset ? 0 : (pending & ~ack) | offer;
      if(reply[2] && reply_ready[2]) file_reply<={64'd1 ^ {63'd0,wrong_id},bad_error ? 32'hfffffe00 : 32'd0,32'd16};
      if(grant_ready[2]) file_reply<=file_reply>>(8*grant_size[2]);
      clk=1;
      for(q=1;q<3;q=q+1) begin
        if(flush[q] || (reply[q] && reply_ready[q])) begin reply[q]<=0; received[q]=0; end
        else if(request[q] && !hold_service[q] && last[q]) reply[q]<=1;
      end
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
  task setup(input integer q);
    integer a,j;
    begin
      a=q*4096; received[q]=0; releases[q]=0;
      for(j=0;j<4096;j=j+1) ram[a+j]=0;
      put(a+258,2,1); put(a,8,BASE+a+768);
      put(a+8,4,q==0 ? 16 : 7);
      if(q==0) begin
        put(a+768,4,4); // FLUSH
        put(a+12,4,32'h10001); put(a+16,8,BASE+1024);
        put(a+24,4,1); put(a+28,2,2); ram[1024]=8'hff;
      end else begin
        put(a+768,4,q==1?48:40); put(a+772,4,q==1?2:38); // FORGET / DESTROY
        put(a+776,8,1); put(a+784,8,9); put(a+808,8,1);
        put(a+12,4,32'h10001); put(a+16,8,BASE+a+775);
        put(a+24,4,q==1 ? 41 : 33);
        if(q==2) begin
          put(a+28,4,32'h20001); put(a+32,8,BASE+a+1024);
          put(a+40,4,5); put(a+44,4,32'h30003);
          put(a+48,8,BASE+a+1040); put(a+56,4,16); put(a+60,4,2);
          for(j=0;j<32;j=j+1) ram[a+1024+j]='hcd;
        end
      end
    end
  endtask
  // Split at seven bytes so storage beats and guest segments don't align.
  task post(input integer kind, input [63:0] sector, input integer n, input bit write);
    integer j;
    begin
      put(768,4,kind); put(776,8,sector); ram[1024]='hff;
      if(n!=0) begin
        put(16,8,BASE+1280); put(24,4,7); put(28,4,write?'h20001:'h20003);
        put(32,8,BASE+1287); put(40,4,n-7); put(44,4,write?'h30001:'h30003);
        put(48,8,BASE+1024); put(56,4,1); put(60,2,2);
        for(j=0;j<n;j=j+1) ram[1280+j]=write ? wire_byte(j) : 'hcd;
      end else begin
        put(16,8,BASE+1024); put(24,4,1); put(28,4,2);
      end
      put(258,2,releases[0]+1); wr(0,'h100,3,0);
    end
  endtask
  task check_local(input integer kind, input [63:0] sector, input integer n, input bit write,
                   input integer code, input integer returned);
    begin
      post(kind,sector,n,write);
      complete_block(code,returned);
      $display("local %d %d %d %d %d %d %d",kind,sector,write?n:0,write?0:n,
               flush_negotiated,ram[1024],returned);
    end
  endtask
  task complete_block(input integer code, input integer n);
    integer loc,j;
    begin
      while(!blk_irq) begin
        if(net_tx_valid) $fatal(1,"unexpected storage request");
        tick;
      end
      loc=520+8*((releases[0]-1)%8);
      if(ram[1024]!==code || {ram[loc+3],ram[loc+2],ram[loc+1],ram[loc]}!==n+1 ||
         ram[514]!==ram[258]) $fatal(1,"bad completion status %h length %h",ram[1024],ram[loc]);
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
            if(blk_irq || ram[1024]!=='hff || offer[0]) $fatal(1,"unconfirmed operation escaped");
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
            if(blk_irq || offer[0] || net_tx_valid || ram[1024]!=='hff ||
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
          if(blk_irq || issued!=0 || offer[0] || ram[1024]!=='hff)
            $fatal(1,"unverified read");
          exchange(op,"valid");
        end
        if(cut!=CANCEL && cut!=TIMEOUT) receive_frame(answer,words,1);
        prior=answer;
      end
      if(cut==CANCEL) begin
        repeat(7) tick; rd(0,20,0);
        if(blk_irq || ram[1024]!=='hff || !net_fenced) $fatal(1,"published after reset");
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
    if(resets!=saved || blk_irq || net_tx_valid || ram[1024]!=='hff) $fatal(1,"early DDR reset");
    hold_return=0; repeat(7) tick; rd(0,20,0);
    if(resets!=saved+1 || passes!=6) $fatal(1,"lost DDR drain");
    setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15); wr(0,'h100,3,0);
    volume(2,CANCEL);
    rebind; wr(0,'h100,3,0); volume(2,STALE);
    // A held block retirement cannot prevent hiprio progress.
    hold_dma[0]=1; wr(0,'h100,3,0); while(!pending[0]) tick;
    saved=resets; wr(0,20,1,0); rd(0,20,15);
    hold_service[2]=1; wr(1,20,1,15); admitted[2:1]=3;
    wr(1,'h104,3,1); wr(1,'h100,3,0);
    while(!fs_irq) tick;
    if(hip_ddr.passes!=1 || fs_ddr.passes!=1) $fatal(1,"missing file DDR staging");
    if(releases[1]!=1 || releases[2]!=0 || !request[2] || resets!=saved || blk_irq)
      $fatal(1,"hiprio or function isolation");
    rd(1,'h200,1); rd(1,'h200,0);
    hold_dma[0]=0; repeat(8) tick; rd(0,20,0); admitted[0]=0;
    if(resets!=saved+1 || flush_negotiated) $fatal(1,"bad reset completion");
    ram[8192+256]=1; hold_service[2]=0;
    while(releases[2]==0) begin
      if(fs_irq) $fatal(1,"split ordinary request faulted");
      tick;
    end
    repeat(12) tick; rd(1,'h200,0); // suppression sampled after publish
    for(saved=0;saved<32;saved=saved+1) begin
      if(saved<5) begin
        if(ram[9216+saved]!==DESTROY_REPLY[saved*8+:8]) $fatal(1,"split reply prefix");
      end else if(saved>=16 && saved<27) begin
        if(ram[9216+saved]!==DESTROY_REPLY[(saved-11)*8+:8]) $fatal(1,"split reply tail");
      end else if(ram[9216+saved]!=='hcd) $fatal(1,"overwrote unused grant");
    end
    if(ram[8192+520]!==16 || ram[4096+520]!==0) $fatal(1,"file used lengths");
    // An input alias of the live hiprio table must fault before service.
    put(8192+258,2,2); put(8192,8,BASE+4096); wr(1,'h104,3,1);
    while(!fs_irq) tick;
    rd(1,'h200,2); rd(1,20,32'h1004f);
    if(releases[2]!=1 || blk_irq) $fatal(1,"cross-ring alias");
    fs_flr=1; tick; fs_flr=0; repeat(4) tick;
    rd(1,20,0); rd(1,28,0);
    // Five plus ten writable bytes cannot hold even the reply header.
    // Reject the final span before reading the guest request.
    setup(1); setup(2); put(8192+56,4,10);
    negotiate(1); ring(1,0,1); ring(1,1,2);
    wr(1,20,1,15); wr(1,'h104,3,1);
    while(!fs_irq) begin
      if(request[2] || (offer[2] && address[2]>=BASE+8192+768))
        $fatal(1,"serviced a short FUSE grant");
      tick;
    end
    rd(1,'h200,2); rd(1,20,32'h1004f);
    if(releases[2]!=0) $fatal(1,"released short FUSE grant");
    fs_flr=1; tick; fs_flr=0; repeat(4) tick;
    $display("PASSED split FUSE headers, unused reply bytes and short grant refusal");
    // Refuse inconsistent FUSE lengths and IDs, or a corrupt DDR word,
    // without publishing an element or changing any guest reply byte.
    for(saved=0;saved<7;saved=saved+1) begin
      setup(1); setup(2); negotiate(1); ring(1,0,1); ring(1,1,2);
      if(saved==0) put(8192+768,4,32'h40028);
      if(saved==5) put(8192+772,4,36); // FUSE_INTERRUPT on the ordinary queue
      bad_error=saved==6; // -512 is not a userspace FUSE errno
      wrong_id=saved==1; file_damage=saved==2; file_hold=saved==4;
      wr(1,20,1,15); wr(1,'h104,3,1);
      if(file_hold) begin
        while(fs_ddr.reads!=2) tick;
        fs_flr=1; tick; fs_flr=0;
        repeat(8) begin if(fs_reset_done) $fatal(1,"file reset before drain"); tick; end
        rd(1,20,32'h1000f); file_hold=0; repeat(12) tick;
      end else begin
        while(!fs_irq) begin
          if(request[2] && (saved==0 || saved==2 || saved==5)) $fatal(1,"unchecked file request");
          if(saved==3 && grant_ready[2]) file_damage=1;
          if(writing[2] && offer[2]) $fatal(1,"file fault leaked guest bytes");
          tick;
        end
        rd(1,'h200,2); rd(1,20,32'h1004f);
        fs_flr=1; tick; fs_flr=0; repeat(6) tick;
      end
      if(releases[2]!=0 || ram[9216]!=='hcd) $fatal(1,"published a rejected reply");
      rd(1,20,0);
    end
    $display("PASSED file DDR staging, wrong ID, corruption and reset drain");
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
    $display("PASSED block DDR staging, corruption and reset drain");
    $display("PASSED MAC retry, stale and damaged frames, ordering and fence");
    $display("PASSED link loss after a write prefix and partial read staging");
    $display("PASSED virtio BAR, three queues, IRQ suppression, isolation and reset");
    $finish;
  end
endmodule
