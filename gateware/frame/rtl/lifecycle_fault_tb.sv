// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Only the lifecycle upset is injected. Commands, reads, aborts, receipts,
// completions and ring credits use their actual dispatch interfaces.
module lifecycle_fault_test;
  reg clk=0, command_valid=0, arm=0, close_req=0, release_req=0;
  reg [1725:0] sideband=0;
  reg [1023:0] registered=0;
  reg [63:0] control_session=17, command_position=0, completion_position=0;
  reg reg_write=0, reg_read=0, read_ready=0, response_valid=0, completion_ready=0;
  reg [11:0] command_reg_address=0; reg [31:0] reg_data=0;
  reg receipt_valid=0, receipt_discard_req=0; reg [511:0] receipt_record=0;
  wire receipt_take,receipt_discard,accepted,rejected,armed_now,closed_now,released_now,reg_write_ok,reg_read_ok;
  wire [63:0] command_consumer,published_position; wire [31:0] reg_read_data;
  wire [454:0] offer; wire [512:0] completion_offer; wire [192:0] read_offer; wire [1725:0] sample;
  tidefs_join_slot dut(.registration_valid(1'b1),.stored_match(1'b1),.proposed(registered),
    .dataset(128'd0),.payload_len(32'd0),.reg_strobe(4'hf),.response_tag(registered[191:64]),
    .response_address(registered[255:192]),.response_bytes(6'd32),.response_data({32{8'hce}}),
    .receipt_head_match(1'b1),.receipt_position(64'd0),.*);
  task tick; begin #1; clk=1; #1; clk=0; #1; end endtask
  task write_word(input [11:0] addr,input [31:0] data,input ok); begin
    command_reg_address=addr; reg_data=data; reg_write=1; #1;
    if (reg_write_ok!==ok) $fatal(1,"lifecycle write %h expected ack %b",addr,ok);
    tick; reg_write=0;
  end endtask
  task fresh; begin
    sideband[259]=1; tick; sideband=0; control_session=control_session+1;
    registered[127:64]=control_session; arm=1; #1;
    if (armed_now!==1) $fatal(1,"no fresh arm after reset"); tick; arm=0;
  end endtask
  task start(input [63:0] op,input [63:0] pos); begin
    write_word(12'h050,pos[31:0]+1,1); write_word(12'h054,0,1);
    registered[191:128]=op; command_position=pos; command_valid=1; #1;
    if (accepted!==1) $fatal(1,"test Join not admitted"); tick; command_valid=0;
  end endtask
  task abort_join; begin
    write_word(12'h100,registered[159:128],1); write_word(12'h104,0,1); write_word(12'h108,1,1);
    if (completion_offer!=={1'b1,256'd0,32'd0,32'd5,64'd1,registered[191:64]}) $fatal(1,"missing terminal record");
  end endtask
  initial begin
    registered[63:0]=64'h0000000000020001; registered[255:192]=64'h0000010000000000;
    registered[287:256]=4096; registered[319:288]=32'h00010001;
    registered[895:832]=1; registered[959:896]=1;
    fresh; start(1,0); abort_join; completion_ready=1; tick; completion_ready=0;
    completion_position=1; start(2,1); abort_join;
    // Real held record, one unreturned completion credit and a published stale receipt.
    write_word(12'h090,1,1); write_word(12'h094,0,1);
    receipt_record[127:0]={64'd1,control_session}; receipt_valid=1; receipt_discard_req=1;
    command_reg_address=12'h0d8; reg_data=1; reg_write=1; completion_ready=1;
    force dut.lifecycle=2'd3; #1;
    if (completion_offer!==0 || sample[256]!==0 || receipt_discard!==0 || reg_write_ok!==0)
      $fatal(1,"reserved lifecycle exposed a completion or queue transfer");
    tick; reg_write=0; receipt_valid=0; receipt_discard_req=0;
    if (dut.completion_producer!==1 || dut.completion_consumer!==0 || dut.receipt_consumer!==0 || command_consumer!==2)
      $fatal(1,"fault advanced a ring cursor");
    // Even a later apparently valid encoding must not re-enable this incarnation.
    force dut.lifecycle=2'd1; #1;
    if (completion_offer!==0 || sample[256]!==0) $fatal(1,"held completion escaped quarantine");
    write_word(12'h0dc,0,0); write_word(12'h090,2,0); write_word(12'h100,2,0);
    command_reg_address=12'h0d0; reg_read=1; #1;
    if ({reg_read_ok,reg_read_data}!==0) $fatal(1,"read after lifecycle fault"); reg_read=0;
    close_req=1; #1; if (closed_now!==0) $fatal(1,"closed quarantined slot"); close_req=0;
    force dut.lifecycle=2'd2; release_req=1; #1; if (released_now!==0) $fatal(1,"released quarantine"); release_req=0;
    release dut.lifecycle; completion_ready=0;
    fresh; start(3,0);
    if (!read_offer[192]) $fatal(1,"no staging request");
    force dut.lifecycle=2'd3; read_ready=1; #1;
    if (read_offer!==0) $fatal(1,"fault issued an unowned staging read"); tick;
    release dut.lifecycle; read_ready=0;
    fresh; start(4,0); read_ready=1; tick; read_ready=0;
    if (dut.reads_drained!==0) $fatal(1,"no owed staging read");
    force dut.lifecycle=2'd3; tick;
    if (dut.reads_drained!==0) $fatal(1,"lifecycle fault erased outstanding read credit");
    response_valid=1; #1;
    if (sample[257]!==0 || sample[255:0]!==0) $fatal(1,"fault forwarded staging bytes");
    tick; response_valid=0; release dut.lifecycle;
    if (dut.reads_drained!==1) $fatal(1,"matching return not accounted for");
    // Now fault an otherwise idle, empty slot. Neither release nor a fresh
    // arm may be granted even if the quarantined state bits are corrected.
    fresh; force dut.lifecycle=2'd3; tick; force dut.lifecycle=2'd2;
    release_req=1; #1; if (released_now!==0) $fatal(1,"fault mimicked clean release");
    tick; release_req=0; force dut.lifecycle=2'd0; control_session=control_session+1;
    arm=1; #1; if (armed_now!==0) $fatal(1,"rearmed quarantine without reset");
    tick; arm=0; release dut.lifecycle;
    fresh; start(5,0); abort_join;
    $display("Reserved lifecycle fences a held record, queue credit and staging traffic until reset"); $finish;
  end
endmodule
