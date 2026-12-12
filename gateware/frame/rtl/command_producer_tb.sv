// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
`timescale 1ns/1ps
// Register-port checks. The integrated watermark test runs actual ring laps.
module command_producer_test;
  reg clk=0, clear=1, open_session=1, addressed=1, producer_write=0;
  reg [11:0] producer_address; reg [31:0] producer_data; reg [3:0] producer_strobe;
  reg [63:0] consumer=0;
  wire [63:0] published_position; wire producer_write_ok;
  tidefs_ring_cursor dut(.device_position(consumer),.*);
  task tick; begin #1; clk=1; #1; clk=0; #1; end endtask
  task write_word(input [11:0] addr, input [31:0] data, input [3:0] mask,
                  input ok, input [63:0] expected); begin
    producer_address=addr; producer_data=data; producer_strobe=mask; producer_write=1; #1;
    if (producer_write_ok!==ok) $fatal(1,"producer write %h:%h mask %h expected ack %b",addr,data,mask,ok);
    tick; producer_write=0;
    if (published_position!==expected) $fatal(1,"producer moved to %h not %h",published_position,expected);
  end endtask
  localparam [11:0] LOW=12'h050, HIGH=12'h054;
  initial begin
    tick; clear=0;
    write_word(LOW,8,15,1,0); write_word(LOW,2,15,1,0); // last complete low wins
    write_word(HIGH,0,15,1,2); write_word(HIGH,0,15,0,2); // high consumed its low
    write_word(LOW,1,15,1,2); write_word(HIGH,0,15,0,2); // rollback above consumer
    write_word(LOW,3,15,1,2); write_word(HIGH,0,3,0,2); write_word(HIGH,0,15,0,2);
    write_word(LOW,3,15,1,2); write_word(LOW,4,8,0,2); write_word(HIGH,0,15,0,2);
    write_word(LOW+1,4,15,0,2); write_word(HIGH,0,15,0,2); // unaligned
    write_word(12'h090,4,15,0,2); write_word(HIGH,0,15,0,2); // receipt bank
    write_word(LOW,3,15,1,2); clear=1; write_word(HIGH,0,15,0,0); clear=0;
    write_word(HIGH,0,15,0,0); // reset invalidated the staged low

    // Unrelated transactions must not consume or replace a legitimate low.
    write_word(LOW,5,15,1,0); addressed=0;
    write_word(LOW,6,15,0,0); write_word(HIGH,0,15,0,0); addressed=1;
    write_word(12'h094,0,15,0,0); write_word(HIGH,0,15,1,5);
    // Disabling the bank discards a pending low but preserves the publication.
    write_word(LOW,6,15,1,5); open_session=0;
    write_word(HIGH,0,15,0,5); open_session=1; write_word(HIGH,0,15,0,5);

    // Seed an otherwise legal pre-edge window rather than simulate 2^32
    // submissions. All transitions under test go through the public port.
    consumer=64'hffff_fffe; dut.published_position=64'hffff_ffff;
    write_word(LOW,0,15,1,64'hffff_ffff); write_word(HIGH,0,15,0,64'hffff_ffff);
    write_word(HIGH,1,15,0,64'hffff_ffff); // invalid commit consumed shadow
    write_word(LOW,0,15,1,64'hffff_ffff); write_word(HIGH,1,15,1,64'h1_0000_0000);
    consumer=64'hffff_ffff_ffff_fffe; dut.published_position=consumer;
    write_word(LOW,32'hffff_ffff,15,1,consumer); write_word(HIGH,32'hffff_ffff,15,1,64'hffff_ffff_ffff_ffff);
    write_word(LOW,0,15,1,64'hffff_ffff_ffff_ffff); write_word(HIGH,0,15,0,64'hffff_ffff_ffff_ffff);
    $display("Producer word pairs preserve publication across partial writes, carry and exhaustion"); $finish;
  end
endmodule
