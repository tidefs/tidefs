// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Drive operation IDs through the public slot. The final carry check seeds
// only the ring positions; it advances the consumer through a real admission.
module watermark_test;
  reg clk=0, command_valid=0, arm=0, completion_ready=0;
  reg [1725:0] sideband=0;
  reg [1023:0] registered=0;
  wire [1725:0] sample;
  wire [454:0] offer;
  wire [512:0] completion_offer;
  wire [192:0] read_offer;
  reg close_req=0, release_req=0;
  wire accepted, rejected, armed_now, closed_now, released_now;
  wire [63:0] command_consumer;
  reg [63:0] completion_position=0;
  reg [63:0] command_position=0; wire [63:0] published_position;
  reg reg_write=0; reg [11:0] command_reg_address; reg [31:0] reg_data;
  reg [3:0] reg_strobe=15; wire reg_write_ok;
  reg reg_read=0; wire reg_read_ok; wire [31:0] reg_read_data;
  reg [63:0] session=64'h8000000000000001;
  tidefs_join_slot dut(.receipt_valid(1'b0),.receipt_discard_req(1'b0),.receipt_head_match(1'b0),.receipt_record(512'd0),.receipt_position(64'd0),.receipt_take(),.receipt_discard(),
    .proposed(registered),.control_session(session),.registration_valid(1'b1),
    .stored_match(1'b1),.dataset(128'd0),.payload_len(32'd0),.read_ready(1'b0),
    .response_valid(1'b0),.response_tag(128'd0),.response_address(64'd0),
    .response_bytes(6'd0),.response_data(256'd0),.*);
  task tick; begin #1; clk=1; #1; clk=0; #1; end endtask
  task word_write(input [11:0] address, input [31:0] data, input ok); begin
    command_reg_address=address; reg_data=data; reg_write=1; #1;
    if (reg_write_ok!==ok) $fatal(1,"producer write %h:%h expected %d",address,data,ok);
    tick; reg_write=0;
  end endtask
  task publish(input [63:0] limit, input ok); reg [63:0] old; begin
    old=published_position; word_write(12'h050,limit[31:0],1);
    if (published_position!==old) $fatal(1,"low word published");
    word_write(12'h054,limit[63:32],ok);
    if (published_position!==(ok ? limit : old)) $fatal(1,"bad commit");
  end endtask
  task submit(input [63:0] op,input fresh); begin
    command_position=command_consumer;
    if (published_position==command_consumer) publish(command_consumer+1'b1,1);
    command_valid=1; registered[191:128]=op; #1;
    if ({accepted,rejected} !== {fresh,!fresh}) $fatal(1,"wrong disposition for %h",op);
    tick; command_valid=0;
    if (fresh) begin
      if (read_offer !== {1'b1,op,session,64'h0000010000000000}) $fatal(1,"wrong read owner");
      // Addressed abort is an ordinary retirement; no read was issued.
      word_write(12'h100,op[31:0],1); word_write(12'h104,op[63:32],1);
      word_write(12'h108,1,1);
      if (completion_offer !== {1'b1,256'd0,32'd0,32'd5,64'd1,op,session}) $fatal(1,"wrong abort");
      completion_ready=1; tick; completion_ready=0; completion_position=completion_position+1;
    end
    if ({offer[390:387],completion_offer[512],read_offer[192]} !== 6'b010000)
      $fatal(1,"not idle or extra offer for %h",op);
  end endtask
  // Keep the owner fresh: the ring window alone must reject the record.
  task refuse_position(input [63:0] pos, op); reg [63:0] before_pos; begin
    before_pos=command_consumer; command_position=pos;
    registered[191:128]=op; command_valid=1; #1;
    if ({accepted,rejected}!==2'b01) $fatal(1,"position %h producer %h at %h",pos,published_position,before_pos);
    tick; command_valid=0;
    if (command_consumer!==before_pos || read_offer!==0 || completion_offer!==0)
      $fatal(1,"bad ring position spent credit");
  end endtask
  task read_word(input [11:0] addr,input ok,input [31:0] want); begin
    command_reg_address=addr; reg_read=1; #1;
    if ({reg_read_ok,reg_read_data}!=={ok,want}) $fatal(1,"position register %h",addr);
    tick; reg_read=0;
  end endtask
  // No clock edges: exercise the instantiated read decoder without updating
  // the source counters. Distinct halves detect both bank and slice swaps.
  task check_position_map;
    integer a; reg [32:0] expected;
    begin
      force dut.command_consumer    = 64'h1111_0001_2222_0002;
      force dut.receipt_consumer    = 64'h3333_0003_4444_0004;
      force dut.completion_producer = 64'h5555_0005_6666_0006;
      force dut.completion_consumer = 64'h7777_0007_8888_0008;
      force dut.decided_position    = 64'h9999_0009_aaaa_000a;
      reg_read=1;
      for (a=0;a<4096;a=a+1) begin
        command_reg_address=a[11:0]; #1;
        case (a)
          'h058: expected={1'b1,32'h2222_0002}; 'h05c: expected={1'b1,32'h1111_0001};
          'h098: expected={1'b1,32'h4444_0004}; 'h09c: expected={1'b1,32'h3333_0003};
          'h0d0: expected={1'b1,32'h6666_0006}; 'h0d4: expected={1'b1,32'h5555_0005};
          'h0d8: expected={1'b1,32'h8888_0008}; 'h0dc: expected={1'b1,32'h7777_0007};
          'h10c: expected={1'b1,32'haaaa_000a}; 'h110: expected={1'b1,32'h9999_0009};
          default: expected=0;
        endcase
        if ({reg_read_ok,reg_read_data}!==expected) $fatal(1,"misrouted position word %h",a);
      end
      command_reg_address=12'h0d8;
      arm=1; #1; if ({reg_read_ok,reg_read_data}!==0) $fatal(1,"read on arm"); arm=0;
      close_req=1; #1; if ({reg_read_ok,reg_read_data}!==0) $fatal(1,"read on close"); close_req=0;
      release_req=1; #1; if ({reg_read_ok,reg_read_data}!==0) $fatal(1,"read on release"); release_req=0;
      sideband[259]=1; #1; if ({reg_read_ok,reg_read_data}!==0) $fatal(1,"read on reset"); sideband[259]=0;
      reg_read=0;
      release dut.command_consumer; release dut.receipt_consumer; release dut.completion_producer;
      release dut.completion_consumer; release dut.decided_position;
    end
  endtask
  // Test session order separately from operation order. Each handoff uses
  // the public close/release port; only the initial edge is a reset.
  task check_session_order;
    begin
      sideband[259]=1; tick; sideband=0;
      try_arm(64'h7fff_ffff_ffff_ffff,1);
      release_empty();
      try_arm(64'h8000_0000_0000_0000,1);
      release_empty();
      try_arm(64'h7fff_ffff_ffff_ffff,0); // delayed arm from two incarnations ago
      try_arm(64'h8000_0000_0000_0000,0);
      try_arm(64'hffff_ffff_ffff_ffff,1);
      release_empty();
      try_arm(64'd1,0); // do not wrap
      try_arm(64'hffff_ffff_ffff_ffff,0);
    end
  endtask
  task try_arm(input [63:0] id,input ok);
    begin
      session=id; arm=1; #1;
      if (armed_now!==ok) $fatal(1,"session %h arm expected %b, observed %b",id,ok,armed_now);
      tick; arm=0;
    end
  endtask
  task release_empty;
    begin
      close_req=1; #1;
      if (closed_now!==1) $fatal(1,"could not close empty session %h",session);
      tick; close_req=0; release_req=1; #1;
      if (released_now!==1) $fatal(1,"could not release empty session %h",session);
      tick; release_req=0;
    end
  endtask
  integer n;
  initial begin
    registered[63:0]=64'h0000000000020001; registered[127:64]=session;
    registered[255:192]=64'h0000010000000000; registered[287:256]=4096;
    registered[319:288]=32'h00010001; registered[895:832]=1; registered[959:896]=1;
    sideband[259]=1; tick; arm=1; #1; if (armed_now!==0) $fatal(1,"reset lost to arm");
    tick; sideband=0; command_valid=1; #1; if (armed_now!==0) $fatal(1,"arm raced command");
    tick; command_valid=0; #1; if (armed_now!==1) $fatal(1,"separate arm required");
    tick; arm=0;
    word_write(12'h104,0,0); // high without low
    word_write(12'h100,0,1); word_write(12'h104,0,0); // operation zero
    word_write(12'h100,1,1); word_write(12'h104,0,1); word_write(12'h108,2,0);
    word_write(12'h108,1,0); // bad trigger value consumed the pair
    // Leave an abort armed across close/release to test session replacement.
    word_write(12'h100,1,1); word_write(12'h104,0,1);
    // A staged low word is not a published head. Close at an empty ring wins
    // against a racing high write, even if a genuine descriptor is present.
    word_write(12'h050,1,1); command_reg_address=12'h054; reg_data=0; reg_write=1;
    registered[191:128]=1; command_valid=1; close_req=1; #1;
    if ({closed_now,accepted,rejected,reg_write_ok}!==4'b1010) $fatal(1,"close lost to fresh command");
    tick; close_req=0; reg_write=0; #1;
    if ({accepted,rejected,read_offer[192],completion_offer[512]}!==4'b0100)
      $fatal(1,"closed slot started or completed new work");
    command_valid=0; read_word(12'h058,1,0); // draining owner can still read
    release_req=1; #1; if (released_now!==1) $fatal(1,"idle drain not released");
    tick; release_req=0; read_word(12'h058,0,0); // disarmed, previous ID still retained
    arm=1; #1; if (armed_now!==0) $fatal(1,"reused just-released ID");
    session=session+1'b1; registered[127:64]=session; #1;
    if (armed_now!==1) $fatal(1,"fresh session did not arm after release");
    tick; arm=0;
    word_write(12'h054,0,0); // previous session's low word is gone
    word_write(12'h108,1,0); // previous session's abort is not armed here
    refuse_position(0,1); publish(65,0); refuse_position(0,1);
    // Even if commit and a valid descriptor share an edge, that descriptor
    // cannot consume the newly published position until the following edge.
    word_write(12'h050,1,1); command_valid=1; command_reg_address=12'h054;
    reg_write=1; reg_data=0; #1;
    if ({reg_write_ok,accepted,rejected}!==3'b101) $fatal(1,"torn commit admitted command");
    tick; reg_write=0; command_valid=0;
    if (command_consumer!==0 || published_position!==1) $fatal(1,"commit moved consumer");
    for (n=1;n<=64;n=n+1) submit(n,1);
    if (command_consumer!==64) $fatal(1,"wrong consumer after one ring lap");
    // A real lap of unacknowledged terminal records: even an authentic
    // head must stall without spending a command or starting a read.
    publish(65,1); registered[191:128]=65; command_position=64; command_valid=1; #1;
    if ({accepted,rejected}!==2'b00) $fatal(1,"full completion ring admitted command");
    tick; command_valid=0;
    if (command_consumer!==64 || read_offer!==0) $fatal(1,"full completion ring spent a command");
    read_word(12'h0d0,1,64); word_write(12'h0d8,65,1); word_write(12'h0dc,0,0);
    read_word(12'h0d8,1,0); // refused over-ack left credit unchanged
    word_write(12'h0d8,64,1); read_word(12'h0d8,1,0); // not the shadow
    command_valid=1; #1;
    if ({accepted,rejected}!==2'b00) $fatal(1,"low consumer word returned completion credit");
    command_valid=0; word_write(12'h0dc,0,1);
    read_word(12'h0dc,1,0); read_word(12'h0d8,1,64);
    // Fault injection, not a reachable transition in the normal lifecycle.
    // Test the read decoder without clocking the fault (lifecycle_fault_tb
    // separately checks sticky quarantine once a rising edge samples it).
    command_reg_address=12'h0d8; reg_read=1; force dut.lifecycle=2'd3; #1;
    if ({reg_read_ok,reg_read_data}!==0) $fatal(1,"read on reserved encoding");
    release dut.lifecycle; dut.lifecycle=2'd1; reg_read=0; read_word(12'h0d8,1,64);
    session=session-1'b1; read_word(12'h0d8,0,0); session=session+1'b1;
    reg_write=1; read_word(12'h0dc,0,0); reg_write=0;
    // Position zero aliases the same physical entry but is not position 64.
    publish(63,0); publish(129,0); refuse_position(65,65); // one past the committed window
    publish(128,1); refuse_position(0,65);
    command_position=64; registered[191:128]=65;
    command_valid=1; #1; if (accepted!==1) $fatal(1,"legal full ring denied");
    command_valid=0;
    submit(0,0); submit(64'h7fffffffffffffff,1); submit(64'h8000000000000000,1);
    submit(64'h7fffffffffffffff,0); submit(64'hffffffffffffffff,1);
    submit(64'hffffffffffffffff,0); submit(0,0); submit(1,0);
    // Operation ID is exhausted; only 67 ring entries were decided.
    read_word(12'h10c,1,67); read_word(12'h110,1,0);
    // Seed a legal empty ring just before carry; use a genuine admission to
    // advance it. The read on the admission edge must sample the old low word.
    word_write(12'h100,32'hffff_ffff,1); // only half an abort when reset arrives
    sideband[259]=1; tick; sideband=0; arm=1; tick; arm=0;
    word_write(12'h104,1,0); // cannot complete the pre-reset abort pair
    dut.command_consumer=64'h7fff_ffff_ffff_ffff;
    dut.doorbell.published_position=64'h7fff_ffff_ffff_ffff;
    // Last free completion position in an otherwise empty legal window.
    completion_position=64'hffff_ffff_ffff_fffe;
    dut.completion_producer=completion_position;
    dut.completion_ack.published_position=completion_position;
    publish(64'h8000_0000_0000_0000,1);
    read_word(12'h059,0,0); read_word(12'h099,0,0); read_word(12'h098,1,0);
    reg_write=1; read_word(12'h058,0,0); reg_write=0;
    read_word(12'h05c,1,32'h7fff_ffff);
    command_position=64'h7fff_ffff_ffff_ffff; registered[191:128]=1; command_valid=1; #1;
    if (accepted!==1) $fatal(1,"carry setup did not admit");
    read_word(12'h058,1,32'hffff_ffff); command_valid=0;
    read_word(12'h05c,1,32'h8000_0000); // high changed: discard entire sample
    read_word(12'h05c,1,32'h8000_0000); read_word(12'h058,1,0); read_word(12'h05c,1,32'h8000_0000);
    read_word(12'h110,1,32'h8000_0000); read_word(12'h10c,1,0);
    read_word(12'h10d,0,0); reg_write=1; read_word(12'h110,0,0); reg_write=0;
    word_write(12'h100,1,1); word_write(12'h104,0,1); word_write(12'h108,1,1);
    if (!completion_offer[512]) $fatal(1,"last completion did not become valid");
    completion_ready=1; read_word(12'h0d0,1,32'hffff_fffe); completion_ready=0;
    read_word(12'h0d4,1,32'hffff_ffff); read_word(12'h0d0,1,32'hffff_ffff);
    word_write(12'h0d8,32'hffff_ffff,1); word_write(12'h0dc,32'hffff_ffff,1);
    read_word(12'h0dc,1,32'hffff_ffff); read_word(12'h0d8,1,32'hffff_ffff);
    publish(64'h8000_0000_0000_0001,1);
    command_position=command_consumer; registered[191:128]=2; command_valid=1; #1;
    if ({accepted,rejected}!==2'b00) $fatal(1,"completion exhaustion admitted command");
    tick; command_valid=0;
    if (completion_offer!==0 || read_offer!==0) $fatal(1,"exhausted ring started work");
    check_position_map;
    check_session_order;
    $display("Addressed position readback exposes only ten words of the active owner");
    $display("Unsigned session and operation order holds across bit 63 and does not wrap at MAX"); $finish;
  end
endmodule
