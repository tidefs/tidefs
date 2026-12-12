// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// One line from the live file adapter drives one rising edge. Command lines
// carry the record and registration; I carries independent register-write and
// receipt offers so the abort trigger can race a real FIFO head. Memory lines carry request-ready and a
// response; delivery lines assert completion-ready. Return the pre-/post-edge
// slot, read and completion offers, sampled VerifyIO pins and dispatch disposition.
module verify_io_test;
  reg clk=0;
  reg [1725:0] sideband;
  reg command_valid, registration_valid, stored_match;
  reg [1023:0] proposed, registered;
  reg [127:0] dataset;
  reg [31:0] payload_len;
  reg [63:0] command_position; wire [63:0] command_consumer, published_position;
  reg reg_write; reg [11:0] command_reg_address; reg [31:0] reg_data;
  reg [3:0] reg_strobe; wire reg_write_ok;
  wire [1725:0] sample;
  reg reg_read; wire reg_read_ok; wire [31:0] reg_read_data; reg [31:0] sampled_word;
  wire accepted, rejected, armed_now, closed_now, released_now;
  reg arm, close_req, release_req; reg [63:0] control_session;
  wire [454:0] offer;
  wire [192:0] read_offer;
  reg read_ready, response_valid;
  reg [127:0] response_tag;
  reg [63:0] response_address;
  reg [5:0] response_bytes;
  reg [255:0] response_data;
  reg [192:0] pre_read;
  reg completion_ready; reg [63:0] completion_position;
  wire [512:0] completion_offer;
  reg [512:0] pre_completion;
  reg [454:0] before_edge;
  // Icarus requires a packed $fgets target. Verilator limits packed string
  // conversion to 256 bytes, less than one command.
`ifdef VERILATOR
  string line;
`else
  reg [8*1100-1:0] line;
`endif
  reg [1725:0] sampled;
  reg [8:0] disposition;
  reg receipt_valid, receipt_head_match, receipt_discard_req; reg [511:0] receipt_record; wire receipt_take,receipt_discard; reg [63:0] receipt_position;
  integer rc;
  reg upset_after_edge, upset_active=0;
`ifdef TIDEFS_SLOT_CUT
  // Cut at the two flop outputs before flattening the simulation cells.
  // A hierarchical force on a flattened alias may not reach its consumers.
  wire [1:0] lifecycle;
  tidefs_join_slot dut(.\lifecycle.i (upset_active ? 2'b11 : lifecycle), .*);
`else
  tidefs_join_slot dut(.*);
`endif
  initial begin
    receipt_discard_req=0; receipt_position=0; receipt_valid=0; receipt_head_match=0; receipt_record=0; reg_read=0; reg_write=0; arm=0; close_req=0; release_req=0; completion_ready=0; read_ready=0; response_valid=0; command_valid=0; registration_valid=0; sideband=1726'd1 << 259; #1; clk=1; #1; clk=0;
    forever begin
      upset_after_edge=0;
      receipt_discard_req=0; receipt_position=0; receipt_valid=0; receipt_head_match=0; receipt_record=0; reg_read=0; reg_write=0; arm=0; close_req=0; release_req=0; completion_ready=0; read_ready=0; response_valid=0;
      rc=$fgets(line,32'h80000000);
      if (rc==0) begin $finish; end
      else if (line=="X\n") begin
        // Upset the state between clocks and through the next sampling edge.
        command_valid=0; registration_valid=0; sideband=0; upset_after_edge=1;
      end else if (rc==433) begin
        command_valid=0; registration_valid=0;
        if ($sscanf(line,"%h",sideband)!=1) $fatal(1,"malformed sideband");
      end else if ($sscanf(line,"A %h %h",control_session,sideband)==2) begin
        arm=1; command_valid=0; registration_valid=0;
      end else if ($sscanf(line,"G %h %h",control_session,command_reg_address)==2) begin
        reg_read=1; command_valid=0; registration_valid=0; sideband=0;
      end else if ($sscanf(line,"I %h %h %h %h %h %h %h %h %h %h %h",reg_write,control_session,command_reg_address,reg_strobe,reg_data,receipt_valid,receipt_head_match,receipt_discard_req,receipt_position,receipt_record,sideband)==11) begin
        command_valid=0; registration_valid=0;
      end else if ($sscanf(line,"Q %h",control_session)==1) begin
        close_req=1; command_valid=0; registration_valid=0; sideband=0;
      end else if ($sscanf(line,"R %h",control_session)==1) begin
        release_req=1; command_valid=0; registration_valid=0; sideband=0;
      end else if ($sscanf(line,"D %h %h %h",control_session,completion_position,sideband)==3) begin
        command_valid=0; registration_valid=0; completion_ready=1;
      end else if ($sscanf(line,"M %h %h %h %h %h %h %h",read_ready,response_valid,response_tag,response_address,response_bytes,response_data,sideband)==7) begin
        command_valid=0; registration_valid=0;
      end else begin
        command_valid=1;
        if ($sscanf(line,"C %h %h %h %h %h %h %h %h",registration_valid,stored_match,command_position,proposed,registered,dataset,payload_len,sideband)!=8)
          $fatal(1,"malformed command transaction");
      end
      #1; before_edge=offer; sampled=sample; pre_read=read_offer; pre_completion=completion_offer; sampled_word=reg_read_data; disposition={receipt_discard,receipt_take,reg_read_ok,reg_write_ok,released_now,closed_now,armed_now,rejected,accepted}; clk=1; #1; clk=0;
`ifdef TIDEFS_SLOT_CUT
      upset_active=upset_after_edge; #1;
`else
      // The mapped state is a net driven by flip-flops, not a writable reg.
      if (upset_active) begin release dut.lifecycle; #1; end
      if (upset_after_edge) begin force dut.lifecycle='1; #1; end
      upset_active=upset_after_edge;
`endif
      $display("%0114h %0114h %0432h %h %049h %049h %0129h %0129h %08h %016h",before_edge,offer,sampled,disposition,pre_read,read_offer,pre_completion,completion_offer,sampled_word,published_position); $fflush();
    end
  end
endmodule
