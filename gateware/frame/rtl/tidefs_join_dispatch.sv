// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Command boundary for the synchronous file transport. The trusted registration
// is selected by queue position, NOT by any address or identity in proposed.
module tidefs_join_dispatch(
  input wire slot_idle, command_valid, registration_valid, stored_match, owner_fresh,
  input wire [1023:0] proposed, registered,
  input wire [127:0] dataset, input wire [31:0] payload_len,
  input wire [1725:0] sideband,
  output wire accepted, rejected, output wire [1725:0] sample);
  wire [63:0] address=proposed[255:192];
  wire [15:0] kind=proposed[303:288];
  wire [127:0] tag=proposed[191:64];
  wire [63:0] ticket=proposed[895:832], binding=proposed[959:896];
  // Sixteen aligned 4096-byte pages starting at 0x100_0000_0000.
  wire shape=proposed[63:0]==64'h0000000000020001 && proposed[1023:960]==0 &&
             address[63:16]==48'h000001000000 && address[11:0]==0 &&
             proposed[287:256]==4096 && proposed[319:304]==1 && (kind==1 || kind==2) &&
             tag[127:64]!=0 && tag[63:0]!=0 && ticket!=0 && binding!=0 && payload_len<=4032;
  wire inspect=slot_idle && !sideband[259] && command_valid && registration_valid;
  wire matches_head=shape && proposed==registered;
  assign accepted=inspect && stored_match && owner_fresh && matches_head;
  assign rejected=inspect && !(stored_match && owner_fresh && matches_head);
  // The descriptor carries neither dataset nor logical length. Both come from
  // the head registration, never from the bytes about to be verified.
  wire [944:0] identity={binding,ticket,1'b1,tag,proposed[831:576],dataset,
                         proposed[575:320],payload_len,kind};
  // Preserve control and the staging reader's beat, but only the accepted
  // descriptor can start a command and provide its captured identity.
  assign sample={sideband[1725:1212],accepted ? identity : sideband[1211:267],
                 sideband[266:259],accepted,sideband[257:0]};
endmodule

// Single-slot file transport participant. sample is the actual VerifyIO bus
// on this edge so the host can check a transfer against its own registration.
module tidefs_join_slot(input wire clk, command_valid, registration_valid, stored_match,
  input wire arm, close_req, release_req, input wire [63:0] control_session,
  output wire armed_now, closed_now, released_now,
  input wire [63:0] command_position, output reg [63:0] command_consumer,
  input wire reg_write, reg_read, input wire [11:0] command_reg_address,
  output wire reg_read_ok, output wire [31:0] reg_read_data,
  input wire [31:0] reg_data, input wire [3:0] reg_strobe,
  output wire reg_write_ok, output wire [63:0] published_position,
  input wire [1023:0] proposed, registered, input wire [127:0] dataset,
  input wire [31:0] payload_len, input wire [1725:0] sideband,
  input wire read_ready, response_valid, input wire [127:0] response_tag,
  input wire [63:0] response_address, input wire [5:0] response_bytes,
  input wire [255:0] response_data, output wire [192:0] read_offer,
  input wire receipt_valid, receipt_head_match, receipt_discard_req, input wire [63:0] receipt_position,
  input wire [511:0] receipt_record, output wire receipt_take, receipt_discard,
  input wire completion_ready, input wire [63:0] completion_position, output wire [512:0] completion_offer,
  output wire accepted, rejected, output wire [1725:0] sample, output wire [454:0] offer);
  // Session installation is a separate trusted control transaction. Descriptor
  // traffic, idle time and terminal takes cannot open or replace a session.
  localparam DISARMED=2'd0, OPEN=2'd1, DRAINING=2'd2;
  // 11 is a fault input, not a don't-care. FSM extraction can discard its
  // decoder and tie lifecycle_fault low when it sees only legal transitions.
  (* fsm_encoding = "none" *) reg [1:0] lifecycle;
  reg [63:0] session_id, watermark;
  wire enabled=!sideband[259];
  wire addressed=session_id!=0 && control_session==session_id;
  // A reserved encoding is neither a drain nor permission to reuse the slot.
  // Block external service on this edge; remember the fault even if the state
  // bits later look valid. Only an explicit destructive reset clears it.
  localparam RESERVED=2'd3;
  reg lifecycle_fault;
  wire healthy=enabled && !lifecycle_fault && lifecycle!=RESERVED;
  wire service=healthy && (lifecycle==OPEN || lifecycle==DRAINING);
  always @(posedge clk) begin
    if (!enabled) lifecycle_fault<=0;
    else if (lifecycle==RESERVED) lifecycle_fault<=1;
  end
  wire [1725:0] stream;
  wire reads_drained;
  wire abort_pulse;
  wire [63:0] abort_operation;
  wire [127:0] abort_tag={abort_operation,control_session};
  // Receipt data comes from the FIFO head response, never the auxiliary bus.
  // The verifier separately checks its captured binding and arbitrates abort.
  wire present_receipt;
  wire [1725:0] controlled={abort_pulse,present_receipt ? receipt_record : 512'd0,
    present_receipt,sideband[1211:1083],
    abort_pulse ? abort_tag : sideband[1082:955],sideband[954:0]};
  tidefs_stage_reader reader(.sideband(controlled),.beat_ready(service && offer[388]), .held(offer[387]), .*);
  wire completion_take;
  wire completion_sink;
  wire [512:0] held_completion;
  tidefs_join_completion completion(.completion_ready(completion_sink),.reset_slot(sideband[259]),
    .completion_offer(held_completion), .*);
  assign completion_offer=service ? held_completion : 513'd0;
  // Raw auxiliary TAKE cannot bypass the completion consumer.
  wire [1725:0] reply={stream[1725:257],completion_take,stream[255:0]};
  // One live slot reserves exactly one terminal publication at admission.
  // An unread entry occupies its credit until the host commits its consumer.
  reg [63:0] completion_producer;
  wire [63:0] completion_consumer;
  wire completion_space=completion_producer!=64'hffff_ffff_ffff_ffff &&
                        completion_producer-completion_consumer<64'd64;
  assign completion_sink=completion_ready && addressed && completion_position==completion_producer &&
                         service && !arm && !close_req && !release_req && completion_space;
  always @(posedge clk) begin
    if (!enabled || armed_now) completion_producer<=0;
    else if (completion_take) completion_producer<=completion_producer+64'd1;
  end
  wire [63:0] receipt_producer;
  reg [63:0] receipt_consumer;
  wire receipt_head=service && receipt_valid && receipt_head_match &&
                    receipt_record[63:0]==session_id && receipt_record[127:64]!=0 &&
                    receipt_position==receipt_consumer && receipt_consumer<receipt_producer;
  // In this single-slot transport, older operation IDs are spent. The
  // current watermark is spent only after its held result transferred.
  assign receipt_discard=receipt_head && receipt_discard_req && (receipt_record[127:64]<watermark ||
                        (receipt_record[127:64]==watermark && offer[389]));
  assign present_receipt=receipt_head && !receipt_discard_req;
  always @(posedge clk) begin
    if (!enabled || armed_now) receipt_consumer<=0;
    else if (receipt_take || receipt_discard) receipt_consumer<=receipt_consumer+64'd1;
  end
  // Clean release retains the unsigned epoch floor. Never reopen any older
  // incarnation, not just the one that most recently released the slot.
  assign armed_now=healthy && arm && !close_req && !release_req && lifecycle==DISARMED &&
                   control_session>session_id && offer[389] && !command_valid;
  assign closed_now=service && close_req && !arm && !release_req && addressed && lifecycle==OPEN &&
                    command_consumer==published_position;
  // The host requests release only after its own queue and storage drain.
  // Never infer that drain from slot idle. Local release is a separate edge.
  assign released_now=service && release_req && !arm && !close_req && addressed &&
                      lifecycle==DRAINING && offer[389] && reads_drained && receipt_consumer==receipt_producer &&
                      completion_consumer==completion_producer && !command_valid;
  // Reads return a single pre-edge word; they never consume a descriptor.
  wire control_access=service && addressed && !arm && !close_req && !release_req;
  // One-past the last ring decision, NOT the operation-ID watermark. Only
  // a held pre-admission error has a decision ahead of its ring consumer.
  reg invalid_pending;
  wire [63:0] decided_position=invalid_pending ? command_consumer+64'd1 : command_consumer;
  // Feed the committed consumer, not the low-word write shadow. A refused
  // read drives both response fields to zero, including on lifecycle edges.
  tidefs_position_read positions(.reset(sideband[259]), .lifecycle(lifecycle),
    .session_id(session_id), .control_session(control_session), .arm(arm),
    .close_req(close_req), .release_req(release_req), .reg_read(reg_read && !lifecycle_fault),
    .reg_write(reg_write), .command_reg_address(command_reg_address),
    .command_consumer(command_consumer), .receipt_consumer(receipt_consumer),
    .completion_producer(completion_producer), .completion_consumer(completion_consumer),
    .decided_position(decided_position), .reg_read_ok(reg_read_ok), .reg_read_data(reg_read_data));
  wire producer_ok, receipt_producer_ok, completion_consumer_ok, abort_ok, abort_trigger;
  tidefs_abort_registers abort_regs(.clk(clk), .clear(!service || released_now),
    .write_enabled(control_access && reg_write && !reg_read),
    .address(command_reg_address), .strobe(reg_strobe), .data(reg_data),
    .write_ok(abort_ok), .trigger(abort_trigger), .operation(abort_operation));
  // Only an already pending Join owns the current watermark. A stale trigger
  // is consumed as a no-op, never saved for a future command.
  assign abort_pulse=abort_trigger && !offer[389] && !offer[387] && abort_operation==watermark;
  assign reg_write_ok=producer_ok || receipt_producer_ok || completion_consumer_ok || abort_ok;
  // Dispatch uses the committed producer from before the edge.
  tidefs_ring_cursor doorbell(.device_position(command_consumer),.clear(!enabled || armed_now),
    .open_session(service && lifecycle==OPEN && !closed_now), .addressed(control_access && !reg_read),
    .producer_address(command_reg_address), .producer_strobe(reg_strobe), .producer_data(reg_data),
    .producer_write(reg_write), .producer_write_ok(producer_ok), .*);
  // Unlike new commands, receipts for admitted operations can be published
  // after close. The receipt and command banks never share a staged low word.
  tidefs_ring_cursor #(.LOW(12'h090)) receipt_doorbell(.clk(clk), .clear(!enabled || armed_now),
    .open_session(service), .addressed(control_access && !reg_read),
    .producer_address(command_reg_address), .producer_strobe(reg_strobe), .producer_data(reg_data),
    .producer_write(reg_write), .producer_write_ok(receipt_producer_ok),
    .device_position(receipt_consumer), .published_position(receipt_producer));
  tidefs_ring_cursor #(.LOW(12'h0d8),.IS_CONSUMER(1)) completion_ack(.clk(clk), .clear(!enabled || armed_now),
    .open_session(service), .addressed(control_access && !reg_read),
    .producer_address(command_reg_address), .producer_strobe(reg_strobe), .producer_data(reg_data),
    .producer_write(reg_write), .producer_write_ok(completion_consumer_ok),
    .device_position(completion_producer), .published_position(completion_consumer));
  wire at_head=command_position==command_consumer && command_consumer<published_position;
  wire [63:0] owner_op=registered[191:128];
  wire owner_fresh=at_head && lifecycle==OPEN && !closed_now && registered[127:64]==session_id && owner_op>watermark;
  wire reject_owned=rejected && stored_match && owner_fresh;
  always @(posedge clk) begin
    if (!enabled) begin lifecycle<=DISARMED; session_id<=0; watermark<=0; end
    else if (armed_now) begin lifecycle<=OPEN; session_id<=control_session; watermark<=0; end
    else if (closed_now) lifecycle<=DRAINING;
    else if (released_now) lifecycle<=DISARMED;
    else if (accepted || reject_owned) watermark<=owner_op;
  end
  tidefs_join_dispatch dispatch(.slot_idle(healthy && offer[389] && completion_space), .sideband(reply), .*);
  // An unconfirmed proposal can be refused, but cannot occupy the slot or
  // retire a command. Only the stored entry owns a future error completion.
  reg [191:0] invalid_owner;
  always @(posedge clk) begin
    if (sideband[259] || completion_take) invalid_pending<=0;
    else if (reject_owned) begin
      invalid_pending<=1;
      invalid_owner<={registered[895:832],registered[191:64]};
    end
  end
  // Valid admission consumes immediately. A malformed stored entry stays at
  // the head under backpressure until its registered error record transfers.
  // at_head implies consumer < producer <= UINT64_MAX; no wrapping advance.
  always @(posedge clk) begin
    if (!enabled || armed_now) command_consumer<=0;
    else if (accepted || (invalid_pending && completion_take)) command_consumer<=command_consumer+64'd1;
  end
  wire [454:0] verified_offer;
  // Refused before admission: held, not stable, no computed digest. Reuse
  // the normal v1 record encoder and its reset/ready priority.
  assign offer=invalid_pending ? {invalid_owner[191:128],4'b0001,
                invalid_owner[127:0],3'd6,256'd0} : verified_offer;
  tidefs_frame_verify verifier(.clk(clk), .sample(sample), .offer(verified_offer),.receipt_take(receipt_take));
endmodule
