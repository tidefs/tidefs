// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Each fixture pairs the original guest bytes with the Rust owner's final
// mapping. A failed posted write may already have changed guest memory.
module queue_test;
  localparam [63:0] GPA=64'h180000000;
  reg clk=0, cold_reset=1, stop=0, bind_valid=0, block, poll=0;
  reg [63:0] base=GPA, limit=GPA+8192, desc=GPA, avail=GPA+256, used=GPA+512;
  reg [7:0] slots=8;
  reg [15:0] start_cursor=16'hffff;
  wire hiprio=!block;
  wire stopped, ready, empty, fault, published, interrupt, service_flush;
  wire [15:0] cursor, head;
  wire dma_valid, dma_write;
  wire [63:0] dma_address;
  wire [4:0] dma_size;
  wire [127:0] dma_data;
  reg dma_ready=0, ack_valid=0, ack_failed=0, service_idle=1;
  reg [127:0] ack_data;
  wire request_valid, request_last, reply_ready, output_ready;
  wire [127:0] request_data;
  wire [4:0] request_size, output_size;
  wire [17:0] input_bytes, capacity;
  reg request_ready=0, reply_valid=0, output_valid=0;
  reg [17:0] reply_length;
  reg [7:0] reply_status;
  reg [127:0] output_data;
  tidefs_split_queue dut(.*);

  reg [15:0] fixture[0:8191];
  reg [7:0] ram[0:8191];
  integer cases=0;
  task tick;
    begin #1; clk=1; #1; clk=0; #1; end
  endtask

  // Move framing in both halves of a Rust fixture. The guest bytes and
  // expected result don't change, only their placement in the chain.
  integer split=0, status_at, redirect;
  task automatic span(input integer index, at, n, flags, link);
    reg [127:0] entry;
    integer j;
    begin
      entry={link[15:0],flags[15:0],n[31:0],GPA+at};
      for(j=0;j<16;j=j+1) fixture[16*index+j]={2{entry[8*j+:8]}};
    end
  endtask
  task automatic reframe(input string name);
    integer j;
    begin
      // End the last header fragment immediately before the write data.
      // A split of 16 puts the whole write in a single readable span.
      for(j=0;j<16;j=j+1) fixture[2032+j]=fixture[768+j];
      if(split<16) span(3,768,split,1,1);
      if(name=="out") begin
        if(split==16) span(3,2032,4112,1,6);
        else span(1,2032+split,4112-split,1,6);
      end else begin
        if(split==16) span(3,768,16,1,7);
        else span(1,2032+split,16-split,1,7);
        status_at=6144;
        fixture[status_at]=fixture[1024];
        fixture[1024][7:0]=fixture[1024][15:8];
        span(7,2048,4097,2,0);
      end
    end
  endtask

  // Cut 1..6: reset during descriptor, input, payload, status, used element,
  // or release. 11..16: fault the corresponding retirement instead.
  localparam OK=0, REFUSED=20, SHORT=21, STALLED=22, BAD_LAYOUT=23, STALE=24;
  task automatic exercise(input string name, input integer cut);
    integer cycles, i, j, reads, writes, data_sent, received, left, n, at, part;
    integer retired_bytes, acknowledgments, stall, wait_service, request_at, want;
    reg [127:0] data;
    reg [197:0] held;
    reg offered, writing, injected, complete, serviced, got_reply, polled;
    reg has_status, has_element, has_release;
    begin
      $readmemh({name,".mem"},fixture);
      status_at=1024;
      redirect=split==0 ? 17 : 113;
      if(split!=0) reframe(name);
      for(i=0;i<8192;i=i+1) ram[i]=fixture[i][15:8];
      block=name!="forget";
      if(cut==STALE) ram[514]=0;
      slots=cut==BAD_LAYOUT ? 3 : 8;
      reply_length=name=="in" ? (cut==SHORT ? 4095 : 4096) : 0;
      reply_status=name=="ioerr" ? 1 : 0;
      want=block ? (name=="out" ? 4112 : 16) : 48;
      cycles=0; reads=0; writes=0; left=0; data_sent=0; received=0; stall=0;
      retired_bytes=0; acknowledgments=0; wait_service=0; part=0; injected=0;
      complete=0; serviced=0; got_reply=0; polled=0; offered=0;
      has_status=0; has_element=0; has_release=0;
      if (stopped!==1) $fatal(1,"owner did not drain before %s",name);
      bind_valid=1; tick; bind_valid=0;
      while(!complete && cycles<6000) begin
        cycles=cycles+1;
        poll=ready && !polled;
        if(poll) polled=1;
        stop=0;
        if(!injected && left>0 && (cut==part || cut==10+part)) begin
          injected=1;
          if(cut<=6) begin stop=1; wait_service=10; end
        end
        if(cut==STALLED && dma_valid && !injected) begin
          injected=1; stop=1; stall=10;
        end
        service_idle=wait_service==0;
        if(wait_service>0) wait_service=wait_service-1;
        dma_ready=stall==0 && cycles%4!=1;
        if(stall>0) stall=stall-1;
        ack_valid=left==1;
        ack_failed=ack_valid && cut==10+part;
        ack_data='x;
        if(ack_valid && !writing)
          for(j=0;j<n;j=j+1) ack_data[j*8+:8]=ram[at+j];
        request_ready=cycles%5!=1 && !stop;
        reply_valid=serviced && !got_reply;
        output_valid=got_reply && data_sent<reply_length && cycles%7!=2;
        output_data='0;
        for(j=0;j<16 && data_sent+j<reply_length;j=j+1)
          output_data[j*8+:8]=fixture[2048+data_sent+j][7:0];
        #1;
        if (service_flush && (request_valid || output_ready || reply_ready || published))
          $fatal(1,"served a cancelled client");
        if (offered && (dma_valid!==1 || held!=={dma_write,dma_address,dma_size,dma_data}))
          $fatal(1,"changed or retracted a stalled offer");
        offered=dma_valid && !dma_ready;
        held={dma_write,dma_address,dma_size,dma_data};
        if(dma_valid && (left!=0 || cut==BAD_LAYOUT)) $fatal(1,"unowned DMA");
        if(dma_valid && dma_ready) begin
          if(dma_address<GPA || dma_address>GPA+8191 || dma_size==0 || dma_size>16 ||
             dma_address+dma_size>GPA+8192 || ^{dma_size,dma_write,dma_address}===1'bx)
            $fatal(1,"bad DMA range");
          at=dma_address-GPA; writing=dma_write; n=dma_size; data=dma_data;
          left=3;
          if(writing) begin
            if(!got_reply || cut>=REFUSED) $fatal(1,"ungranted write");
            writes=writes+1;
            if(at>=2048 && at!=status_at) begin
              part=3;
              if(at!=2048+retired_bytes || has_status || has_element) $fatal(1,"misordered payload");
            end else if(at==status_at) begin
              part=4;
              if(!block || n!=1 || has_status || retired_bytes!=reply_length) $fatal(1,"early status");
            end else if(at==572) begin
              part=5;
              if(has_element || n!=8 || (block && !has_status)) $fatal(1,"early element");
            end else if(at==514) begin
              part=6;
              if(!has_element || n!=2 || has_release) $fatal(1,"early index");
            end else $fatal(1,"unexpected store");
          end else begin
            reads=reads+1; part=at<128 ? 1 : at>=768 ? 2 : 9;
            if(part==2 && cut==REFUSED) $fatal(1,"read before validating the entire chain");
          end
        end else if(left>0) begin
          left=left-1;
          if(left==0) begin
            acknowledgments=acknowledgments+1;
            if(writing) begin
              for(j=0;j<n;j=j+1) ram[at+j]=data[j*8+:8];
              case(part)
                3: retired_bytes=retired_bytes+n;
                4: has_status=1;
                5: has_element=1;
                6: has_release=1;
              endcase
            end
          end
        end
        if(request_valid && request_ready) begin
          if(cut==REFUSED || head!==3 || input_bytes!==want || request_size==0 || request_size>16)
            $fatal(1,"wrong service request %s",name);
          if(block && received==0 && request_size!==16) $fatal(1,"incomplete header");
          for(j=0;j<request_size;j=j+1) begin
            request_at=received<(block?16:48) ? 768+received : 2048+received-16;
            if(request_data[j*8+:8]!==fixture[request_at][15:8]) $fatal(1,"bad request data");
            received=received+1;
          end
          if(request_last!==(received==want)) $fatal(1,"request boundary");
          // A producer rewriting its output descriptor after validation
          // cannot redirect any store. Restore the test byte at completion.
          if(name=="in" && request_last) ram[redirect]=ram[redirect]^8'h10;
          serviced=request_last;
        end
        if(reply_valid && reply_ready) got_reply=1;
        if(output_ready && output_valid) begin
          if(output_size==0 || output_size>16) $fatal(1,"output demand");
          data_sent=data_sent+output_size;
        end
        if(published) begin
          if(cut!=OK || !has_release || !ack_valid || !got_reply || data_sent!=reply_length)
            $fatal(1,"unearned completion");
          complete=1;
        end
        tick;
        if(stopped) begin
          if(!injected || !service_idle || offered || left!=0 || acknowledgments!=reads+writes)
            $fatal(1,"premature stop");
          complete=1;
        end
        if(fault) begin
          if(cut==OK || (cut>=1 && cut<=6) || cut==STALLED || left!=0)
            $fatal(1,"unexpected fault %s cut %0d after %0d",name,cut,cycles);
          if(cut>=11 && cut<=16 && !injected) $fatal(1,"missed fault cut");
          complete=1;
        end
      end
      if(!complete) $fatal(1,"timeout %s cut %0d",name,cut);
      ack_valid=0; ack_failed=0; #1;
      if(cut==OK || cut==REFUSED) begin
        if(cut==OK && (cursor!==0 || !ready)) $fatal(1,"cursor did not wrap");
        if(cut==REFUSED && !fault) $fatal(1,"accepted invalid chain");
        if(name=="in" && serviced) ram[redirect]=ram[redirect]^8'h10;
        // The software owner counts the status store even after an
        // untouched read grant. The card reports the initialized prefix.
        if(name=="ioerr" && {ram[579],ram[578],ram[577],ram[576]}!==0)
          $fatal(1,"used length claimed unwritten data");
        for(i=0;i<8192;i=i+1)
          if(!(name=="ioerr" && i==576) && ram[i]!==fixture[i][7:0]) $fatal(1,"guest mismatch %s at %0d",name,i);
      end
      if(cut==OK && split==0) $display("%s: %0d clocks, %0d reads, %0d writes",name,cycles,reads,writes);
      poll=0; reply_valid=0; output_valid=0; service_idle=1;
      if(cut==OK) begin
        // The wrapped cursor must see no second head, not replay the first.
        poll=1; tick; poll=0; tick;
        if(dma_valid!==1 || dma_address!==GPA+256 || dma_write || dma_size!==4)
          $fatal(1,"missed repoll");
        dma_ready=1; tick; ack_valid=1; ack_data=0; #1;
        if(interrupt!==1) $fatal(1,"missed completion interrupt");
        tick; ack_valid=0; #1;
        if(!empty || !ready || published || cursor!==0) $fatal(1,"wrapped empty queue");
      end
      if(fault) begin tick; if(!fault || dma_valid || ready) $fatal(1,"fault not fenced"); end
      stop=1; tick; stop=0; cases=cases+1;
    end
  endtask
  // One 64-byte BATCH_FORGET split at every byte. A larger table in
  // the standalone owner also lets us try a 65th span. The card offers 64.
  task automatic full_chain(input bit extra);
    integer i, j, at, got, writes, reads, cycles;
    reg [127:0] entry;
    begin
      for(i=0;i<8192;i=i+1) ram[i]=0;
      slots=extra ? 128 : 64; start_cursor=0; block=0;
      desc=GPA+2048; avail=GPA+256; used=GPA+576;
      ram[258]=1; ram[1280]=64+extra; ram[1284]=42; ram[1288]=1;
      ram[1320]=1; ram[1328]=9; ram[1336]=1;
      for(i=0;i<64+extra;i=i+1) begin
        entry[63:0]=GPA+1280+i; entry[95:64]=1;
        entry[111:96]=i+1<64+extra; entry[127:112]=i+1;
        for(j=0;j<16;j=j+1) ram[2048+16*i+j]=entry[j*8+:8];
      end
      got=0; writes=0; reads=0; cycles=0;
      dma_ready=1; request_ready=1; reply_length=0; reply_status=0;
      bind_valid=1; tick; bind_valid=0;
      while(!fault && cursor==0 && cycles<5000) begin
        cycles=cycles+1; poll=ready; reply_valid=got==64; #1;
        if(request_valid) begin
          if(extra || input_bytes!==64 || capacity!==0 || request_size!==1 ||
             request_data[7:0]!==ram[1280+got] || request_last!==(got==63))
            $fatal(1,"wrong byte in full chain at %0d",got);
          got=got+1;
        end
        if(dma_valid) begin
          at=dma_address-GPA;
          if(dma_write) begin
            if(extra || got!=64 || (writes==0 ? at!=580 : at!=578) || writes>=2)
              $fatal(1,"unearned full chain publication");
            writes=writes+1;
          end else if(at>=1280 && at<2048) begin
            if(extra || at!=1280+reads || dma_size!=1) $fatal(1,"unexpected payload DMA");
            reads=reads+1;
          end
          ack_data='x;
          for(j=0;j<dma_size;j=j+1) ack_data[j*8+:8]=ram[at+j];
          tick; ack_valid=1;
        end
        tick; ack_valid=0;
      end
      if(fault!==extra || cursor!==(extra ? 0 : 1) || writes!=(extra ? 0 : 2) ||
         reads!=(extra ? 0 : 64)) $fatal(1,"full chain outcome");
      reply_valid=0; poll=0; stop=1; tick; stop=0;
    end
  endtask
  integer k;
  initial begin
    tick; cold_reset=0;
    exercise("in",OK); exercise("out",OK); exercise("flush",OK);
    exercise("ioerr",OK); exercise("forget",OK);
    exercise("overlap",REFUSED); exercise("metadata",REFUSED); exercise("cycle",REFUSED);
    exercise("unmapped",REFUSED); exercise("mixed",REFUSED); exercise("indirect",REFUSED);
    exercise("overrun",REFUSED); exercise("badhead",REFUSED); exercise("wrap",REFUSED);
    exercise("in",SHORT); exercise("in",STALLED); exercise("in",BAD_LAYOUT); exercise("in",STALE);
    for(k=1;k<=6;k=k+1) begin exercise("in",k); exercise("in",k+10); end
    exercise("in",OK);
    $display("PASSED %0d split-ring transactions",cases);
    for(split=1;split<=16;split=split+1) begin
      exercise("in",OK); exercise("out",OK); exercise("ioerr",OK);
    end
    $display("PASSED every block header split and shared status on success and error");
    full_chain(0); full_chain(1);
    $display("PASSED all 64 FUSE spans and rejected the 65th before payload DMA");
    $finish;
  end
endmodule
