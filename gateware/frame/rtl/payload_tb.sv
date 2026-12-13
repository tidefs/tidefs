// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Exercise the entire DDR extent independently of the BAR's small guest mapping.
module payload_test;
  reg clk=0, cold_reset=1, cancel=0, start=0, release_bank=0;
  reg [12:0] words;
`ifdef FILE_FRAME
  localparam WIDTH=11, LIMIT=4224;
`else
  localparam WIDTH=12, LIMIT=4096;
`endif
  reg [WIDTH-1:0] extent;
  localparam [23:0] BASE={{WIDTH{1'b1}},{(24-WIDTH){1'b0}}};
  reg sink_valid=0, source_ready=0, cmd_ready=0, wdata_ready=0, rdata_valid=0;
  reg [4:0] sink_size, source_size;
  reg [127:0] sink_data;
  reg [255:0] rdata_data;
  wire idle, verified, damaged, sink_ready, source_valid, cmd_valid, cmd_we;
  wire wdata_valid, rdata_ready;
  wire [23:0] cmd_addr;
  wire [255:0] wdata_data;
  wire [31:0] wdata_we;
  wire [127:0] source_data;
`ifdef FILE_FRAME
  tidefs_file_payload_store dut(.*);
`else
  tidefs_payload_store dut(.*);
`endif
  reg [255:0] mem[0:LIMIT-1];
  function automatic [7:0] pattern(input integer i);
    pattern=(i*17)^(i>>8)^(i>>16);
  endfunction
  task tick;
    begin #1; clk=1; #1; clk=0; #1; end
  endtask
  localparam NORMAL=0, CORRUPT=1, CANCEL_CMD=2, CANCEL_DATA=3;
  task automatic exercise(input integer n, input integer cut);
    integer sent, issued, stored, reads, returned, delivered, cycles, j, delay;
    reg stalled, dropping, done;
    reg [24:0] offer;
    begin
      sent=0; issued=0; stored=0; reads=0; returned=0; delivered=0; cycles=0; delay=0;
      stalled=0; dropping=0; done=0; words=n; extent='1; start=1; cancel=0;
      if(!idle) $fatal(1,"extent not free");
      tick; start=0; words=0; extent=0;
      while(!done && cycles<160000) begin
        cycles=cycles+1;
        if(!sink_valid && sent<n*32 && !dropping && cycles%11!=0) begin
          sink_valid=1; sink_size=(sent%16)+1;
          if(sent+sink_size>n*32) sink_size=n*32-sent;
          sink_data='x;
          for(j=0;j<sink_size;j=j+1) sink_data[j*8+:8]=pattern(sent+j);
        end
        cmd_ready=cycles%5!=1;
        wdata_ready=stored<issued && cycles%3!=2;
        if(cut==CANCEL_CMD && cmd_valid && issued==1 && delay<10) begin
          cmd_ready=0; delay=delay+1;
        end
        if(cut==CANCEL_DATA && stored<issued && issued==2 && delay<10) begin
          wdata_ready=0; delay=delay+1;
        end
        cancel=delay==2; start=dropping;
        if(cancel) begin dropping=1; sink_valid=0; end
        rdata_valid=returned<reads;
        rdata_data=rdata_valid ? mem[returned] : 'x;
        if(cut==CORRUPT && returned==n-1) rdata_data[255]=~rdata_data[255];
        source_size=(delivered%13)+4;
        if(delivered+source_size>n*32) source_size=n*32-delivered;
        source_ready=cycles%5>1;
        #1;
        if(idle || !rdata_ready) $fatal(1,"lost reservation");
        if(stalled && (!cmd_valid || {cmd_we,cmd_addr}!==offer)) $fatal(1,"changed stalled command");
        stalled=cmd_valid && !cmd_ready; offer={cmd_we,cmd_addr};
        if(wdata_valid!==(stored<issued)) $fatal(1,"missing write on demand");
        if(wdata_valid) begin
          if(wdata_we!=='1) $fatal(1,"masked payload");
          for(j=0;j<32;j=j+1)
            if(wdata_data[8*j+:8]!==pattern(stored*32+j)) $fatal(1,"input at %0d:%0d",stored,j);
          if(wdata_ready) begin mem[stored]=wdata_data; stored=stored+1; end
        end
        if(cmd_valid && cmd_ready) begin
          if(cmd_addr!==BASE+(cmd_we ? issued : reads)) $fatal(1,"escaped extent");
          if(cmd_we) begin
            if(issued>=n || reads!=0) $fatal(1,"unexpected store");
            issued=issued+1;
          end else begin
            if(stored!=n || reads>=n || dropping) $fatal(1,"unexpected load");
            reads=reads+1;
          end
        end
        if(rdata_valid) begin mem[returned]=~mem[returned]; returned=returned+1; end
        if(dropping && (source_valid || sink_ready || verified || damaged)) $fatal(1,"cancel ignored");
        if((verified || damaged) && returned!=n) $fatal(1,"early verdict");
        if(source_valid) begin
          if(!verified || cut!=NORMAL || delivered>=n*32) $fatal(1,"unverified release");
          for(j=0;j<source_size;j=j+1)
            if(source_data[8*j+:8]!==pattern(delivered+j)) $fatal(1,"output at %0d",delivered+j);
          if(source_ready) delivered=delivered+source_size;
        end
        if(sink_valid && sink_ready) begin sent=sent+sink_size; sink_valid<=0; end
        if(damaged && cut!=CORRUPT) $fatal(1,"unexpected corruption");
        if(verified && cut!=NORMAL) $fatal(1,"accepted corrupt payload");
        release_bank=damaged || delivered==n*32;
        clk=1; #1; clk=0; #1;
        done=idle;
      end
      if(!done || issued!=stored || returned!=reads || stalled ||
          (dropping ? (stored!=2 || delay!=10) : (returned!=n || sent!=n*32)) ||
          (delivered!=(cut==NORMAL ? n*32 : 0))) $fatal(1,"incomplete case %0d after %0d clocks",cut,cycles);
      $display("payload words=%0d cut=%0d clocks=%0d",n,cut,cycles);
      start=0; cancel=0; release_bank=0; rdata_valid=0; wdata_ready=0; sink_valid=0;
    end
  endtask
  initial begin
    tick; cold_reset=0;
    words=LIMIT+1; start=1; tick; start=0;
    if(!idle || cmd_valid || sink_ready) $fatal(1,"admitted a word beyond the extent");
`ifdef FILE_FRAME
    exercise(LIMIT,CORRUPT);
    exercise(LIMIT,NORMAL);
    $display("PASSED DDR staging through 132 KiB and damaged page 33");
`else
    exercise(16,CANCEL_CMD);
    exercise(16,CANCEL_DATA);
    exercise(144,CORRUPT);
    exercise(LIMIT,NORMAL);
    exercise(144,NORMAL);
    $display("PASSED DDR staging through 128 KiB and cancelled writes");
`endif
    $finish;
  end
endmodule
