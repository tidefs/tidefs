// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Decoded endpoint, host memory and scripted service. No PCI link or disk.
module card_test;
  reg clk=0, cold_reset=1, bar_valid=0, bar_write=0, bar_function=0;
  reg [11:0] bar_address=0;
  reg [3:0] bar_enable=0;
  reg [31:0] bar_data=0;
  wire [31:0] bar_result;
  localparam [63:0] BASE=64'h180000000;
  reg [63:0] blk_base=BASE, blk_limit=BASE+4096, fs_base=BASE+4096, fs_limit=BASE+12288;
  reg [63:0] sectors=64'h100000007;
  reg blk_flr=0, fs_flr=0;
  wire blk_irq, fs_irq, blk_reset_done, fs_reset_done, flush_negotiated;
  wire [2:0] offer, writing, flush, request, last, reply_ready;
  wire [63:0] address[0:2];
  wire [4:0] size[0:2], bytes[0:2];
  wire [127:0] data[0:2], payload[0:2];
  reg [2:0] ack=0, idle=7, reply=0, hold_dma=0, hold_service=0;
  reg [127:0] response[0:2];
`define PORT(p,i) \
  .p``_dma_valid(offer[i]), .p``_dma_write(writing[i]), .p``_dma_ready(1'b1), \
  .p``_dma_address(address[i]), .p``_dma_size(size[i]), .p``_dma_data(data[i]), \
  .p``_ack_valid(ack[i]), .p``_ack_failed(1'b0), .p``_ack_data(response[i]), \
  .p``_service_idle(idle[i]), .p``_service_flush(flush[i]), \
  .p``_request_valid(request[i]), .p``_request_ready(!hold_service[i]), \
  .p``_request_last(last[i]), .p``_request_size(bytes[i]), .p``_request_data(payload[i]), \
  .p``_reply_valid(reply[i]), .p``_reply_ready(reply_ready[i]), \
  .p``_reply_length(18'd0), .p``_reply_status(8'd0), \
  .p``_capacity(), .p``_input_bytes(), .p``_output_ready(), .p``_output_size(), \
  .p``_output_valid(1'b0), .p``_output_data(128'd0)
  tidefs_virtio_card dut(`PORT(blk,0), `PORT(hip,1), `PORT(fs,2), .*);
`undef PORT

  reg [7:0] ram[0:12287];
  reg [2:0] pending=0, store, admitted=0;
  reg [127:0] value[0:2];
  integer offset[0:2], count[0:2], received[0:2], releases[0:2];
  integer resets=0, cycles=0;
  task tick;
    integer q,j,a;
    begin
      cycles=cycles+1;
      if(cycles>1800) $fatal(1,"card timeout");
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
      if(blk_reset_done) begin
        if(pending[0] || !idle[0]) $fatal(1,"reset acknowledged before drain");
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
        if(request[q] && !hold_service[q]) begin
          if(flush[q]) $fatal(1,"request during reset");
          for(j=0;j<bytes[q];j=j+1)
            if(payload[q][8*j+:8]!==ram[4096*q+768+received[q]+j]) $fatal(1,"service data");
          received[q]=received[q]+bytes[q];
          if(last[q] && received[q]!=(q==0?16:q==1?48:40)) $fatal(1,"service length");
        end
      end
      pending=cold_reset ? 0 : (pending & ~ack) | offer;
      clk=1;
      for(q=0;q<3;q=q+1) begin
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
  task negotiate(input bit f);
    begin
      wr(f,20,1,1); wr(f,20,1,3); rd(f,16,f?32'h2ffff:32'h1ffff);
      rd(f,4,f?0:32'h206); wr(f,0,15,1); rd(f,4,19);
      wr(f,0,15,2); rd(f,4,0);
      wr(f,12,15,f?0:32'h206); wr(f,8,15,1); wr(f,12,15,19);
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
      put(a+8,4,q==0?16:q==1?48:40);
      if(q==0) begin
        put(a+768,4,4); // FLUSH
        put(a+12,4,32'h10001); put(a+16,8,BASE+1024);
        put(a+24,4,1); put(a+28,2,2); ram[1024]=8'hff;
      end else begin
        put(a+768,4,q==1?48:40); put(a+772,4,q==1?2:38); // FORGET / DESTROY
        put(a+776,8,1); put(a+784,8,9); put(a+808,8,1);
      end
    end
  endtask
  integer saved;
  initial begin
    setup(0); setup(1); setup(2); tick; cold_reset=0;
    rd(0,20,0); rd(1,20,0); rd(0,'h300,7); rd(0,'h304,1);
    rd(0,'h308,4096); rd(0,'h30c,32);
    rd(1,'h300,32'h65646974); rd(1,'h304,32'h7366); rd(1,'h324,1);
    wr(0,20,1,1); wr(0,20,1,3); wr(0,12,15,32'h10000206);
    wr(0,8,15,1); wr(0,12,15,19); wr(0,20,1,11); rd(0,20,3);
    wr(0,20,1,0); wr(0,'h100,3,0); rd(0,20,0);
    negotiate(0); ring(0,0,0); negotiate(1); ring(1,0,1); ring(1,1,2);
    wr(0,20,1,15); admitted[0]=1; wr(0,'h100,3,0);
    if(!flush_negotiated) $fatal(1,"lost flush feature");
    while(!blk_irq) tick;
    if(ram[514]!==1 || ram[1024]!==0 || ram[520]!==1) $fatal(1,"block DMA");
    rd(0,'h200,1); rd(0,'h200,0);
    // Withhold the next block retirement and a service lease independently.
    hold_dma[0]=1; idle[0]=0; wr(0,'h100,3,0); while(!pending[0]) tick;
    saved=resets; wr(0,20,1,0); rd(0,20,15);
    hold_service[2]=1; wr(1,20,1,15); admitted[2:1]=3;
    wr(1,'h104,3,1); wr(1,'h100,3,0);
    while(!fs_irq) tick;
    if(releases[1]!=1 || releases[2]!=0 || !request[2] || resets!=saved || blk_irq)
      $fatal(1,"hiprio or function isolation");
    rd(1,'h200,1); rd(1,'h200,0);
    hold_dma[0]=0; repeat(4) tick; rd(0,20,15);
    idle[0]=1; repeat(4) tick; rd(0,20,0); admitted[0]=0;
    if(resets!=saved+1 || flush_negotiated) $fatal(1,"bad reset completion");
    ram[8192+256]=1; hold_service[2]=0;
    while(releases[2]==0) tick;
    repeat(12) tick; rd(1,'h200,0); // suppression sampled after publish
    // An input alias of the live hiprio table must fault before service.
    put(8192+258,2,2); put(8192,8,BASE+4096); wr(1,'h104,3,1);
    while(!fs_irq) tick;
    rd(1,'h200,2); rd(1,20,32'h1004f);
    if(releases[2]!=1 || blk_irq) $fatal(1,"cross-ring alias");
    fs_flr=1; tick; fs_flr=0; repeat(4) tick;
    rd(1,20,0); rd(1,28,0);
    // With the file function detached, extend the block aperture. A span
    // one byte over size_max must fail even when all of it is mapped.
    admitted=0; blk_limit=BASE+8192; setup(0);
    put(16,8,BASE+2048); put(24,4,4097); put(28,4,32'h20003);
    put(32,8,BASE+1024); put(40,4,1); put(44,2,2);
    negotiate(0); ring(0,0,0); wr(0,20,1,15); admitted[0]=1; wr(0,'h100,3,0);
    while(!blk_irq) begin
      if(request[0]) $fatal(1,"admitted a span larger than size_max");
      tick;
    end
    rd(0,'h200,2); rd(0,20,79);
    if(releases[0]!=0) $fatal(1,"published oversize request");
    $display("PASSED virtio BAR, three queues, IRQ suppression, isolation and reset");
    $finish;
  end
endmodule
