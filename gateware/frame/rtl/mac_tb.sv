// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ps/1ps
// Exercise the actual dual-clock RAM and the toggle round trips. Drive on
// falling edges. Do not rely on a common clock, or on all clocks running.
module mac_test;
  reg clk=0, tx_clk=0, rx_clk=0, run_sys=1, run_tx=1;
  integer tx_half=3200, rx_half=3201;
  always #5000 if (run_sys) clk=~clk;
  always #(tx_half) if (run_tx) tx_clk=~tx_clk;
  always #(rx_half) rx_clk=~rx_clk;
  reg cold_reset=1, tx_reset=1, rx_reset=1;
  reg sink_valid=0, sink_last=0, tx_ready=0;
  reg [63:0] sink_data;
  reg rx_valid=0, rx_good=0, rx_last=0;
  reg [7:0] rx_keep;
  reg [63:0] rx_data;
  wire sink_ready, tx_valid, tx_last, source_valid, source_last, rx_drop;
  wire [63:0] tx_data, source_data;
  wire [7:0] tx_keep;
  tidefs_mac_bridge dut(.*);

  function automatic [63:0] word(input integer id, input integer i);
    // Toggle each lane independently. In particular bits 44, 53 and 62
    // must not mirror bits 8, 17 and 26 in a 72-bit block RAM.
    word={id^32'hcafebabe, ~i} ^ (64'b1 << (i%64));
  endfunction
  integer sent=0, taken=0, received=0, drops=0, pos=0, index=0;
  integer tx_id, tx_words, rx_ids[0:15], rx_sizes[0:15];
  reg stalled=0;
  always @(posedge tx_clk) begin
    if(tx_reset) begin pos=0; stalled=0; end
    else begin
      if((stalled || pos!=0) && tx_valid!==1) $fatal(1,"gap in TX");
      if(tx_valid) begin
        if(tx_keep!==255 || tx_data!==word(tx_id,pos) || tx_last!==(pos==tx_words-1))
          $fatal(1,"TX data at frame %0d word %0d",tx_id,pos);
        if(tx_ready) begin
          if(tx_last) begin sent=sent+1; pos=0; end
          else pos=pos+1;
        end
      end
      stalled=tx_valid && !tx_ready;
    end
  end
  always @(posedge clk) if(!cold_reset) begin
    if(sink_valid && sink_ready && sink_last) begin
      taken=taken+1;
      if(taken!=sent) $fatal(1,"TX retired before MAC acceptance");
    end
    if(index!=0 && source_valid!==1) $fatal(1,"gap in RX");
    if(source_valid) begin
      if(source_data!==word(rx_ids[received],index) || source_last!==(index==rx_sizes[received]-1))
        $fatal(1,"RX frame %0d word %0d",received,index);
      if(source_last) begin received=received+1; index=0; end
      else index=index+1;
    end
  end
  always @(posedge rx_clk) if(!rx_reset && rx_drop) begin
    if(!(rx_valid && rx_last)) $fatal(1,"early drop");
    drops=drops+1;
  end

  task automatic send(input integer id, input integer n);
    integer i;
    begin
      tx_id=id; tx_words=n;
      for(i=0;i<n;i=i+1) begin
        @(negedge clk); sink_valid=1; sink_data=word(id,i); sink_last=i==n-1;
        @(posedge clk);
        if(!sink_last && sink_ready!==1) $fatal(1,"stalled TX prefix");
        while(!sink_ready) @(posedge clk);
      end
      @(negedge clk); sink_valid=0;
    end
  endtask
  // Back-to-back inputs, with an optional gap before the final status.
  task automatic packet(input integer id, input integer n, input integer short_lane,
                        input bit good, input integer gap);
    integer i;
    begin
      for(i=0;i<n;i=i+1) begin
        if(i==n-1) repeat(gap) begin @(negedge rx_clk); rx_valid=0; end
        @(negedge rx_clk); rx_valid=1; rx_last=i==n-1; rx_good=rx_last && good;
        rx_keep=i==short_lane ? 8'h7f : 8'hff; rx_data=word(id,i);
      end
    end
  endtask
  task idle_rx;
    begin @(negedge rx_clk); rx_valid=0; end
  endtask
  initial begin #100000000; $fatal(1,"clock crossing timeout"); end
  initial begin
    rx_ids[0]=1; rx_sizes[0]=84; rx_ids[1]=2; rx_sizes[1]=20;
    rx_ids[2]=9; rx_sizes[2]=20; rx_ids[3]=10; rx_sizes[3]=84;
    rx_ids[4]=11; rx_sizes[4]=20;
    // Hold each domain in reset beyond the 100 ns UNISIM startup.
    repeat(15) @(negedge clk); cold_reset=0; tx_reset=0; rx_reset=0;
    // Stop the system side. Fill both slots. The third frame must be
    // dropped even though the first slot returns before its last word.
    run_sys=0;
    packet(1,84,-1,1,7); packet(2,20,-1,1,0);
    fork
      begin repeat(3) @(negedge rx_clk); run_sys=1; end
      packet(3,84,-1,1,160);
    join
    idle_rx;
    if(drops!=1 || received!=2) $fatal(1,"overload or ordering");
    packet(4,20,0,1,0); packet(5,84,63,1,0); packet(6,84,-1,0,5);
    packet(7,19,-1,1,0); packet(8,212,-1,1,0); packet(9,20,-1,1,5);
    idle_rx;
    wait(received==3); if(drops!=6) $fatal(1,"missing RX refusal");
    @(negedge tx_clk); run_tx=0;
    fork
      begin send(21,84); send(22,20); end
      begin
        repeat(400) @(negedge clk);
        if(taken || !sink_valid || !sink_last) $fatal(1,"stopped TX clock lost ownership");
        run_tx=1;
        repeat(200) begin @(negedge tx_clk); tx_ready=($time%7)>1; end
        tx_ready=1;
      end
      begin
        rx_half=7301; packet(10,84,-1,1,0); packet(11,20,-1,1,0); idle_rx;
      end
    join
    wait(received==5);
    if(drops!=6 || sent!=2 || taken!=2) $fatal(1,"wrong crossing count");
    // Isolate both ends before destructive reset. No retained RAM bytes
    // may escape to the next owner, even with an unconsumed TX offer.
    tx_ready=0;
    fork : pending
      send(23,20);
      begin wait(tx_valid); @(negedge tx_clk); disable pending; end
    join
    sink_valid=0; cold_reset=1; tx_reset=1; rx_reset=1;
    repeat(5) @(negedge clk); tx_half=7103; tx_ready=1;
    cold_reset=0; tx_reset=0; rx_reset=0;
    repeat(15) @(negedge clk);
    if(sent!=2 || received!=5) $fatal(1,"stale work after reset");
    send(24,84);
    if(sent!=3 || taken!=3) $fatal(1,"reset reuse");
    $display("PASSED MAC clock crossings, stalls, overload, malformed frames and reset");
    $finish;
  end
endmodule
