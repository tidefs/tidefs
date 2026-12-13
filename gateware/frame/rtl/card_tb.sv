// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Decoded endpoint, host memory, a live volume and scripted filesystem replies.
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
  wire [63:0] vol_sector, vol_command_id;
  wire [17:0] vol_length;
  wire [2:0] vol_op;
  wire vol_cancel, vol_command_valid, vol_sink_valid, vol_sink_last;
  wire vol_result_ready, vol_source_ready;
  wire [11:0] ddr_extent=12'hfff;
  wire ddr_cmd_valid, ddr_cmd_we, ddr_wdata_valid, ddr_rdata_ready;
  wire [23:0] ddr_cmd_addr;
  wire [255:0] ddr_wdata_data;
  wire [31:0] ddr_wdata_we;
  reg ddr_cmd_ready=0, ddr_wdata_ready=0, ddr_rdata_valid=0;
  reg [255:0] ddr_rdata_data, memory[0:15];
  integer issued=0, stored=0, reads=0, returned=0, passes=0;
  reg corrupt=0, hold_return=0, stalled=0;
  reg [24:0] held;
  wire [127:0] vol_sink_data;
  reg vol_command_ready=0, vol_sink_ready=0, vol_result_valid=0, vol_source_valid=0;
  reg vol_result_ok=0, vol_result_stable=0;
  reg [63:0] vol_result_id=0, previous_id=0;
  reg [17:0] vol_result_bytes=0;
  reg [4095:0] stage;
  wire [127:0] vol_source_data=stage[127:0];
  wire vol_storage_idle=idle[0];
  reg [8*1100-1:0] line;
  integer sent=0, consumed=0;
`define DMA(p,i) \
  .p``_dma_valid(offer[i]), .p``_dma_write(writing[i]), .p``_dma_ready(1'b1), \
  .p``_dma_address(address[i]), .p``_dma_size(size[i]), .p``_dma_data(data[i]), \
  .p``_ack_valid(ack[i]), .p``_ack_failed(1'b0), .p``_ack_data(response[i])
`define PORT(p,i) `DMA(p,i), \
  .p``_service_idle(idle[i]), .p``_service_flush(flush[i]), \
  .p``_request_valid(request[i]), .p``_request_ready(!hold_service[i]), \
  .p``_request_last(last[i]), .p``_request_size(bytes[i]), .p``_request_data(payload[i]), \
  .p``_reply_valid(reply[i]), .p``_reply_ready(reply_ready[i]), \
  .p``_reply_length(18'd0), .p``_reply_status(8'd0), \
  .p``_capacity(), .p``_input_bytes(), .p``_output_ready(), .p``_output_size(), \
  .p``_output_valid(1'b0), .p``_output_data(128'd0)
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
      if(cycles>26000) $fatal(1,"card timeout DDR %0d/%0d %0d/%0d",stored,issued,returned,reads);
      ddr_cmd_ready=cycles%5!=1;
      ddr_wdata_ready=stored<issued && cycles%4!=3;
      ddr_rdata_valid=returned<reads && cycles%3!=2 && !(hold_return && returned==15);
      ddr_rdata_data=ddr_rdata_valid ? memory[returned] : 'x;
      if(corrupt && returned==15) ddr_rdata_data[255]=~ddr_rdata_data[255];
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
            if(ddr_wdata_data[8*j+:8]!==(((32*stored+j)*13+1)&255)) $fatal(1,"DDR input at %0d:%0d",stored,j);
          memory[stored]=ddr_wdata_data; stored=stored+1;
        end
        if(ddr_rdata_valid) begin
          memory[returned]=~memory[returned]; // never reread after verification
          returned=returned+1;
          if(returned==16) begin
            issued=0; stored=0; reads=0; returned=0; passes=passes+1;
          end
        end
        if(ddr_cmd_valid && ddr_cmd_ready) begin
          if(ddr_cmd_addr!=={ddr_extent,12'b0}+(ddr_cmd_we ? issued : reads)) $fatal(1,"DDR address");
          if(ddr_cmd_we) begin
            if(issued==16 || reads!=0) $fatal(1,"unreserved write");
            issued=issued+1;
          end else begin
            if(stored!=16 || reads==16) $fatal(1,"unreserved read");
            reads=reads+1;
          end
        end
      end
      if(blk_reset_done) begin
        if(stalled || issued!=stored || returned!=reads) $fatal(1,"DDR reuse before drain");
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
        if(q!=0 && request[q] && !hold_service[q]) begin
          if(flush[q]) $fatal(1,"request during reset");
          for(j=0;j<bytes[q];j=j+1)
            if(payload[q][8*j+:8]!==ram[4096*q+768+received[q]+j]) $fatal(1,"service data");
          received[q]=received[q]+bytes[q];
          if(last[q] && received[q]!=(q==1?48:40)) $fatal(1,"service length");
        end
      end
      if(vol_sink_valid && vol_sink_ready) begin
        if(sent>=512) $fatal(1,"write overflow");
        stage[sent*8+:128]=vol_sink_data; sent=sent+16;
        if(vol_sink_last!==(sent==512)) $fatal(1,"wrong write boundary");
      end
      if(vol_source_valid && vol_source_ready) begin
        consumed=consumed+16;
        if(consumed>512) $fatal(1,"read overflow");
        stage<=stage>>128;
      end
      pending=cold_reset ? 0 : (pending & ~ack) | offer;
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
  // Split at seven bytes so storage beats and guest segments don't align.
  task post(input integer kind, input [63:0] sector, input integer n, input bit write);
    integer j;
    begin
      put(768,4,kind); put(776,8,sector); ram[1024]='hff;
      if(n!=0) begin
        put(16,8,BASE+1280); put(24,4,7); put(28,4,write?'h20001:'h20003);
        put(32,8,BASE+1287); put(40,4,n-7); put(44,4,write?'h30001:'h30003);
        put(48,8,BASE+1024); put(56,4,1); put(60,2,2);
        for(j=0;j<n;j=j+1) ram[1280+j]=write ? j*13+1 : 'hcd;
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
        if(vol_command_valid) $fatal(1,"unexpected storage request");
        tick;
      end
      loc=520+8*((releases[0]-1)%8);
      if(ram[1024]!==code || {ram[loc+3],ram[loc+2],ram[loc+1],ram[loc]}!==n+1 ||
         ram[514]!==ram[258]) $fatal(1,"bad completion status %h length %h",ram[1024],ram[loc]);
      for(j=0;j<n;j=j+1) begin
        if(n==20 && ram[1280+j]!==vol_serial[8*j+:8]) $fatal(1,"wrong ID byte %0d",j);
        if(n==512 && ram[1280+j]!==((j*13+1)&255)) $fatal(1,"wrong read at %0d",j);
      end
      rd(0,'h200,1); rd(0,'h200,0);
    end
  endtask
  localparam LIVE=0, SHORT=1, UNSTABLE=2, CANCEL=3, DAMAGED=4;
  task volume(input integer op, input integer cut);
    integer n;
    begin
      n=op==2 ? 0 : 512;
      while(!vol_command_valid) tick;
      repeat(3) tick;
      if(!vol_command_valid || vol_op!==op || vol_length!==n ||
         vol_sector!==(n==0 ? 0 : enable_flush ? 15 : 14) || vol_command_id!==previous_id+1)
        $fatal(1,"wrong volume command %0d, id %0d",vol_op,vol_command_id);
      vol_command_ready=1; tick; vol_command_ready=0; idle[0]=0;
      sent=0; consumed=0; stage=0;
      while(!vol_result_ready) begin
        vol_sink_ready=cycles%3!=0; tick;
      end
      vol_sink_ready=0;
      if(sent!==(op==1 ? n : 0)) $fatal(1,"short write");
      // A stale successful result, including across function reset, must not
      // advance to reply or issue DMA. Keep the current result backpressured.
      vol_result_valid=1; vol_result_bytes=n; vol_result_ok=1; vol_result_stable=1;
      vol_result_id=previous_id; tick; vol_result_valid=0;
      previous_id=vol_command_id;
      repeat(6) begin
        if(!vol_result_ready || offer[0] || blk_irq || ram[1024]!=='hff) $fatal(1,"early reply");
        tick;
      end
      if(cut==CANCEL) begin
        blk_flr=1; tick; blk_flr=0;
        if(!vol_cancel || vol_result_ready) $fatal(1,"no storage cancellation");
        repeat(5) tick; rd(0,20,15);
        idle[0]=1; repeat(5) tick; rd(0,20,0);
        if(blk_irq || ram[1024]!=='hff) $fatal(1,"published after reset");
      end else begin
        if(cut==LIVE || cut==DAMAGED) begin
          $display("volume %d %d %d %d %01024h",vol_op,vol_sector,vol_length,flush_negotiated,stage); $fflush();
          if(!$fgets(line,32'h80000000) || $sscanf(line,"done %h",stage)!=1)
            $fatal(1,"lost member result");
        end
        vol_result_id=previous_id; vol_result_valid=1;
        vol_result_bytes=cut==SHORT ? n-1 : n; vol_result_stable=cut!=UNSTABLE;
        tick; vol_result_valid=0;
        if(op==0 && (cut==LIVE || cut==DAMAGED)) begin
          while(consumed<n) begin
            vol_source_valid=cycles%4!=0; tick;
          end
          vol_source_valid=0;
        end
        idle[0]=1;
        complete_block(cut==LIVE ? 0 : 1, (op==0 && cut==LIVE) ? n : 0);
      end
    end
  endtask
  integer saved;
  initial begin
    if(!$fgets(line,32'h80000000) || $sscanf(line,"attach %h %h",sectors,vol_serial)!=2)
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
    post(1,15,512,1); volume(1,LIVE);
    post(4,0,0,0); volume(2,LIVE);
    post(0,15,512,0); volume(0,LIVE);
    check_local(8,0,20,0,0,20);
    if(passes!=2) $fatal(1,"missing DDR pass");
    corrupt=1; post(0,15,512,0); volume(0,DAMAGED);
    for(saved=0;saved<512;saved=saved+1)
      if(ram[1280+saved]!=='hcd) $fatal(1,"exposed damaged read");
    post(1,15,512,1); complete_block(1,0); previous_id=previous_id+1;
    if(passes!=4) $fatal(1,"missing damaged pass");
    corrupt=0;
    post(0,15,512,0); volume(0,SHORT);
    if(ram[1280]!=='hcd) $fatal(1,"short result changed payload");
    post(1,15,512,1); volume(1,UNSTABLE);
    check_local(0,64'hffffffffffffffff,512,0,1,0);
    check_local(1,15,511,1,1,0);
    check_local(1,15,512,0,1,0);
    check_local(7,0,0,0,2,0);
    check_local(4,1,0,0,1,0);
    hold_return=1; post(1,15,512,1);
    while(returned!=15 || reads!=16) tick;
    saved=resets; blk_flr=1; tick; blk_flr=0;
    repeat(20) tick; rd(0,20,15);
    if(resets!=saved || blk_irq || vol_command_valid || ram[1024]!=='hff) $fatal(1,"early DDR reset");
    hold_return=0; repeat(7) tick; rd(0,20,0);
    if(resets!=saved+1 || passes!=6) $fatal(1,"lost DDR drain");
    previous_id=previous_id+1;
    setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15); wr(0,'h100,3,0);
    volume(2,CANCEL);
    setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15); wr(0,'h100,3,0);
    volume(2,LIVE);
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
    // A guest declining FLUSH is still owed a stable completion. No later
    // flush or read on this attachment can make this write durable for it.
    enable_flush=0; setup(0); negotiate(0); ring(0,0,0); wr(0,20,1,15);
    if(flush_negotiated) $fatal(1,"flush unexpectedly enabled");
    admitted[0]=1; check_local(4,0,0,0,2,0);
    post(1,14,512,1); volume(1,LIVE);
    wr(0,20,1,0); repeat(5) tick; rd(0,20,0);
    // With the file function detached, extend the block aperture. A span
    // one byte over size_max must fail even when all of it is mapped.
    admitted=0; blk_limit=BASE+8192; setup(0);
    put(16,8,BASE+2048); put(24,4,4097); put(28,4,32'h20003);
    put(32,8,BASE+1024); put(40,4,1); put(44,2,2);
    negotiate(0); ring(0,0,0); wr(0,20,1,15); admitted[0]=1; wr(0,'h100,3,0);
    while(!blk_irq) begin
      if(vol_command_valid) $fatal(1,"admitted a span larger than size_max");
      tick;
    end
    rd(0,'h200,2); rd(0,20,79);
    if(releases[0]!=0) $fatal(1,"published oversize request");
    if(passes!=7) $fatal(1,"unexpected DDR traffic");
    $display("PASSED seven block DDR passes, corruption and reset drain");
    $display("PASSED virtio BAR, three queues, IRQ suppression, isolation and reset");
    $finish;
  end
endmodule
